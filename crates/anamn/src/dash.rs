//! Local dashboard. Binds loopback only. Same store key as the CLI.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

use anamn_core::store::{Error, Memory, Store};

pub fn serve(
    store: &mut Store,
    bind: &str,
    port: u16,
    json: bool,
    token: Option<String>,
) -> Result<(), Error> {
    let host = loopback_host(bind)?;
    let listener = TcpListener::bind((host, port)).map_err(Error::from)?;
    let addr = listener.local_addr().map_err(Error::from)?;
    if !addr.ip().is_loopback() {
        return Err(Error::Invalid(format!(
            "dash: refused non-loopback bind {}",
            addr.ip()
        )));
    }
    // A supplied credential is *registered* (bounded, labelled, audited), not
    // merely validated: the listener needs a row to authenticate against.
    // Registration is refused loudly for a secret whose row was revoked
    // (#273 findings 7, 8, 9).
    let alias = match token.as_deref().filter(|t| !t.is_empty()) {
        Some(t) => Some(
            store
                .token_register_alias(
                    t,
                    anamn_core::store::Scope::Write,
                    anamn_core::store::token::ALIAS_TTL_SECS,
                )
                .map_err(|e| Error::Invalid(format!("dash: cannot register --token: {e}")))?,
        ),
        None => None,
    };
    let base = format!("http://{addr}");
    // With a token, the printed URL carries it so a browser click works;
    // the API also accepts it as an `Authorization: Bearer` header.
    let url = match token.as_deref() {
        Some(t) => format!("{base}/?token={t}"),
        None => base.clone(),
    };
    if json {
        println!(
            "{}",
            serde_json::json!({
                "ok": true,
                "schema": anamn_core::store::SCHEMA_VERSION,
                "data": {
                    "url": url,
                    "bind": addr.ip().to_string(),
                    "port": addr.port(),
                    "auth": if token.is_some() { "token" } else { "none" },
                    "token_name": alias.as_ref().map(|a| a.name.clone()),
                    "token_scope": alias.as_ref().map(|a| a.scope.name()),
                    "token_expires_at": alias.as_ref().and_then(|a| a.expires_at),
                }
            })
        );
    } else if let Some(ref a) = alias {
        println!(
            "anamn dash {url}\n  token required (header `Authorization: Bearer <token>` or ?token=);\n  \
             registered as `{}` ({} scope, expires at {}; revoke with `anamn token revoke {}`); Ctrl-C to stop",
            a.name,
            a.scope.name(),
            a.expires_at
                .map(|e| e.to_string())
                .unwrap_or_else(|| "never".to_string()),
            a.name,
        );
    } else if token.is_some() {
        println!(
            "anamn dash {url}\n  token required (header `Authorization: Bearer <token>` or ?token=); Ctrl-C to stop"
        );
    } else {
        println!(
            "anamn dash {base} (loopback only, no token: every local user can read it; pass --token to require one; Ctrl-C to stop)"
        );
    }
    let _ = std::io::stdout().flush();
    let _ = ctrlc::set_handler(move || {
        eprintln!("\nanamn dash stopped.");
        std::process::exit(0);
    });
    for incoming in listener.incoming() {
        let mut stream = match incoming {
            Ok(s) => s,
            Err(_) => continue,
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        if let Err(e) = handle(store, &mut stream, token.as_deref(), addr.port()) {
            let body = format!("error: {e}");
            let _ = write_res(
                &mut stream,
                "500 Internal Server Error",
                "text/plain; charset=utf-8",
                body.as_bytes(),
            );
        }
    }
    Ok(())
}

/// Refuse a write-class route for a credential that cannot write, and report
/// whether it was refused. `None` means the console was started without a
/// token, so it is loopback-only and every route is allowed (W4, #80).
fn deny_without_write(
    auth: Option<&anamn_core::store::AuthToken>,
    stream: &mut TcpStream,
    route: &str,
) -> bool {
    if auth.map(|a| a.scope.can_write()).unwrap_or(true) {
        return false;
    }
    let body = format!("forbidden: {route} requires write or admin scope");
    let _ = write_res(
        stream,
        "403 Forbidden",
        "text/plain; charset=utf-8",
        body.as_bytes(),
    );
    true
}

fn loopback_host(bind: &str) -> Result<&'static str, Error> {
    match bind {
        "127.0.0.1" | "localhost" => Ok("127.0.0.1"),
        "::1" => Ok("::1"),
        other => Err(Error::Invalid(format!(
            "dash: bind {other} refused; only 127.0.0.1, localhost, or ::1"
        ))),
    }
}

fn handle(
    store: &mut Store,
    stream: &mut TcpStream,
    token: Option<&str>,
    port: u16,
) -> Result<(), Error> {
    let (method, target, headers, body) = match read_req(stream) {
        Req::Ok(m, t, h, b) => (m, t, h, b),
        other => {
            let (status, msg) = match other {
                Req::TooLarge => ("413 Payload Too Large", "request body too large"),
                _ => ("400 Bad Request", "bad request"),
            };
            let _ = write_res(stream, status, "text/plain; charset=utf-8", msg.as_bytes());
            return Ok(());
        }
    };
    // DNS rebinding: a foreign name resolved to 127.0.0.1 reaches this
    // socket with its own Host. Refuse it, or none, before anything is
    // read (#381).
    if !header_value(&headers, "host").is_some_and(|h| loopback_authority(h, port)) {
        let _ = write_res(
            stream,
            "403 Forbidden",
            "text/plain; charset=utf-8",
            b"forbidden: Host is not this loopback console",
        );
        return Ok(());
    }
    // Every route — including `/api/shutdown` — needs the token when one
    // is configured: the point is that other local users cannot read or
    // stop the store (W4, #80). With no token configured nothing below is
    // consulted at all.
    let presented = bearer_token(&headers)
        .or_else(|| query_param(&target, "token"))
        .or_else(|| cookie_token(&headers));

    // Precedence: a console with no configured credential checks none, and a
    // credential the browser merely *carries* there is ignored rather than
    // validated — a stale `anamn_dash_token` cookie (cookies are keyed by
    // host, not port) or a bookmarked `?token=` link outlives the console
    // that minted it, and validating it turned a token-less console into 401s
    // for that browser (#273 round-2 review, finding 1).
    let auth_record = if token.is_none() {
        None
    } else if let Some(pres) = &presented {
        match store.token_validate(pres) {
            Ok(tok) => Some(tok),
            Err(e) => {
                let msg = format!("unauthorized: {e}");
                let _ = write_res(
                    stream,
                    "401 Unauthorized",
                    "text/plain; charset=utf-8",
                    msg.as_bytes(),
                );
                return Ok(());
            }
        }
    } else {
        let _ = write_res(
            stream,
            "401 Unauthorized",
            "text/plain; charset=utf-8",
            b"unauthorized: dash token required (?token= or Authorization: Bearer)",
        );
        return Ok(());
    };

    // A page load that carried the token in its URL gets a cookie, so
    // the dashboard's own links and fetches keep working instead of
    // 401ing one click later (W4 review). `/api/*` keeps accepting
    // `?token=` directly, which is the documented script form.
    let is_api = target.split('?').next().unwrap_or("/").starts_with("/api/");
    if token.is_some()
        && !is_api
        && let Some(pres) = &presented
        && cookie_token(&headers).as_deref() != Some(pres)
        && bearer_token(&headers).is_none()
    {
        let path = target.split('?').next().unwrap_or("/");
        let extra = format!(
            "Location: {path}\r\nSet-Cookie: anamn_dash_token={pres}; Path=/; HttpOnly; SameSite=Strict\r\n"
        );
        let _ = write_res_with(
            stream,
            "302 Found",
            "text/plain; charset=utf-8",
            b"see other",
            &extra,
        );
        return Ok(());
    }

    let path = target.split('?').next().unwrap_or("/");
    if path == "/api/shutdown" {
        // POST only: a cross-site `<img src>` is a GET that carries no
        // Origin, so the Origin check below cannot see it (#381).
        if method != "POST" {
            let _ = write_res(
                stream,
                "405 Method Not Allowed",
                "text/plain; charset=utf-8",
                b"POST only",
            );
            return Ok(());
        }
        // Stopping the console is write-class, like `/api/action`: `read` is
        // documented as "read Dash routes", and a read credential used to be
        // able to stop the operator's server (#273 finding 5).
        if deny_without_write(auth_record.as_ref(), stream, "/api/shutdown") {
            return Ok(());
        }
        if !same_origin_post(&headers, port) {
            let _ = write_res(
                stream,
                "403 Forbidden",
                "text/plain; charset=utf-8",
                b"cross-origin shutdown refused",
            );
            return Ok(());
        }
        let is_json = target.contains("json");
        if is_json {
            let _ = write_res(
                stream,
                "200 OK",
                "application/json",
                b"{\"ok\":true,\"message\":\"anamn dash stopped\"}",
            );
        } else {
            let body = b"<!doctype html><html><head><meta charset=utf-8><title>anamn dash stopped</title>\
<style>body{font:16px/1.4 system-ui;max-width:32rem;margin:4rem auto;text-align:center}</style></head>\
<body><h1>anamn dash stopped</h1><p>The local dashboard server has shut down. You can close this tab.</p></body></html>";
            let _ = write_res(stream, "200 OK", "text/html; charset=utf-8", body);
        }
        let _ = stream.flush();
        std::process::exit(0);
    }
    // State-changing calls reuse the same store methods as the CLI, in one
    // route so the form is trivial (#138). They sit behind the token check
    // above, exactly like `/api/shutdown`.
    if method == "POST" && path == "/api/action" {
        if deny_without_write(auth_record.as_ref(), stream, "/api/action") {
            return Ok(());
        }
        // CSRF guard: a browser sends `Origin` on a cross-origin POST.
        // Accept a missing Origin (curl/scripts) or a loopback one; refuse
        // a foreign page even when no token is configured (#138).
        if !same_origin_post(&headers, port) {
            let _ = write_res(
                stream,
                "403 Forbidden",
                "text/plain; charset=utf-8",
                b"cross-origin action refused",
            );
            return Ok(());
        }
        return dash_action(store, &target, &body, stream);
    }
    if method != "GET" {
        let _ = write_res(
            stream,
            "405 Method Not Allowed",
            "text/plain; charset=utf-8",
            b"GET only",
        );
        return Ok(());
    }
    let path = target.split('?').next().unwrap_or("/");
    match path {
        "/" | "/index.html" => {
            let q = query_param(&target, "q").unwrap_or_default();
            let nonce = script_nonce()?;
            let html = page(store, &q, &nonce)?;
            // Only the script this response carries may run: injected markup
            // gets no script, no outbound fetch, no foreign form target (#381).
            let csp = format!(
                "Content-Security-Policy: default-src 'none'; script-src 'nonce-{nonce}'; \
                 style-src 'unsafe-inline'; connect-src 'self'; img-src 'self'; \
                 form-action 'self'; frame-ancestors 'none'; base-uri 'none'\r\n"
            );
            let _ = write_res_with(
                stream,
                "200 OK",
                "text/html; charset=utf-8",
                html.as_bytes(),
                &csp,
            );
        }
        "/health" => {
            let body = serde_json::json!({"ok": true, "loopback": true});
            let _ = write_res(
                stream,
                "200 OK",
                "application/json",
                body.to_string().as_bytes(),
            );
        }
        "/api/memories" => {
            let items: Vec<_> = store.list_live()?.into_iter().take(100).collect();
            let _ = write_res(
                stream,
                "200 OK",
                "application/json",
                serde_json::to_vec(&items)
                    .unwrap_or_else(|_| b"[]".to_vec())
                    .as_slice(),
            );
        }
        "/api/search" => {
            let q = query_param(&target, "q").unwrap_or_default();
            let items = if q.trim().is_empty() {
                store.list_live()?.into_iter().take(100).collect()
            } else {
                store.search(&q)?
            };
            let _ = write_res(
                stream,
                "200 OK",
                "application/json",
                serde_json::to_vec(&items)
                    .unwrap_or_else(|_| b"[]".to_vec())
                    .as_slice(),
            );
        }
        "/api/conflicts" => {
            let items = store.all_open_conflicts()?;
            let _ = write_res(
                stream,
                "200 OK",
                "application/json",
                serde_json::to_vec(&items)
                    .unwrap_or_else(|_| b"[]".to_vec())
                    .as_slice(),
            );
        }
        "/api/review" => {
            let days: u64 = query_param(&target, "older_than")
                .and_then(|s| s.parse().ok())
                .unwrap_or(90);
            let items = anamn_core::maintain::review_candidates(
                store,
                anamn_core::store::now_secs(),
                days as i64 * 86_400,
            )?;
            let items: Vec<_> = items.into_iter().take(100).collect();
            let _ = write_res(
                stream,
                "200 OK",
                "application/json",
                serde_json::to_vec(&items)
                    .unwrap_or_else(|_| b"[]".to_vec())
                    .as_slice(),
            );
        }
        "/api/maintain" => {
            let days: u64 = query_param(&target, "older_than")
                .and_then(|s| s.parse().ok())
                .unwrap_or(90);
            let items = anamn_core::maintain::maintain_proposals(
                store,
                anamn_core::store::now_secs(),
                days as i64 * 86_400,
            )?;
            let _ = write_res(
                stream,
                "200 OK",
                "application/json",
                serde_json::to_vec(&items)
                    .unwrap_or_else(|_| b"[]".to_vec())
                    .as_slice(),
            );
        }
        "/api/graph" => {
            let id = query_param(&target, "id").unwrap_or_default();
            if id.trim().is_empty() {
                let _ = write_res(
                    stream,
                    "400 Bad Request",
                    "text/plain; charset=utf-8",
                    b"id required (?id=<memory>)",
                );
                return Ok(());
            }
            let neighbors = store.neighbors(&id)?;
            let mut seen = std::collections::HashSet::new();
            let mut nodes = Vec::new();
            let mut edges = Vec::new();
            if let Ok(root) = store.get(&id) {
                seen.insert(root.id.clone());
                nodes.push(serde_json::json!({"id": root.id, "facets": root.facets, "version": root.version}));
            }
            for n in &neighbors {
                edges.push(
                    serde_json::json!({"from": id, "to": n.id, "relation": n.relation.name()}),
                );
                if seen.insert(n.id.clone()) {
                    match store.get(&n.id) {
                        Ok(m) => nodes.push(
                            serde_json::json!({"id": m.id, "facets": m.facets, "version": m.version}),
                        ),
                        Err(_) => nodes.push(serde_json::json!({"id": n.id})),
                    }
                }
            }
            let body = serde_json::json!({"root": id, "nodes": nodes, "edges": edges});
            let _ = write_res(
                stream,
                "200 OK",
                "application/json",
                body.to_string().as_bytes(),
            );
        }
        p if p.starts_with("/api/history/") => {
            let id = p.trim_start_matches("/api/history/");
            if id.is_empty() || id.contains('/') {
                let _ = write_res(
                    stream,
                    "404 Not Found",
                    "text/plain; charset=utf-8",
                    b"not found",
                );
                return Ok(());
            }
            let versions = store.history(id);
            let body = match versions {
                Ok(versions) => {
                    let conflicts = store.open_conflicts(id).unwrap_or_default();
                    let linked = store.neighbors(id).unwrap_or_default();
                    serde_json::json!({"versions": versions, "open_conflicts": conflicts, "linked": linked})
                }
                Err(_) => serde_json::json!({"error": "not-found"}),
            };
            let status = if body.get("error").is_some() {
                "404 Not Found"
            } else {
                "200 OK"
            };
            let _ = write_res(
                stream,
                status,
                "application/json",
                body.to_string().as_bytes(),
            );
        }
        p if p.starts_with("/api/memory/") => {
            let id = p.trim_start_matches("/api/memory/");
            if id.is_empty() || id.contains('/') {
                let _ = write_res(
                    stream,
                    "404 Not Found",
                    "text/plain; charset=utf-8",
                    b"not found",
                );
                return Ok(());
            }
            match store.get(id) {
                Ok(m) => {
                    let _ = write_res(
                        stream,
                        "200 OK",
                        "application/json",
                        serde_json::to_vec(&m)
                            .unwrap_or_else(|_| b"{}".to_vec())
                            .as_slice(),
                    );
                }
                Err(_) => {
                    let _ = write_res(
                        stream,
                        "404 Not Found",
                        "text/plain; charset=utf-8",
                        b"not found",
                    );
                }
            }
        }
        _ => {
            let _ = write_res(
                stream,
                "404 Not Found",
                "text/plain; charset=utf-8",
                b"not found",
            );
        }
    }
    Ok(())
}

/// True when a POST is same-origin or not from a browser. Only the
/// state-changing routes need this: the read routes do not mutate. A
/// missing `Origin` (curl, scripts) passes; a present one must be exactly
/// this console, never a name that merely starts like it (#381).
fn same_origin_post(headers: &str, port: u16) -> bool {
    if let Some(site) = header_value(headers, "sec-fetch-site")
        && !matches!(site.to_ascii_lowercase().as_str(), "same-origin" | "none")
    {
        return false;
    }
    match header_value(headers, "origin") {
        None => true,
        // The port is part of the origin: a portless one is port 80.
        Some(o) => o
            .to_ascii_lowercase()
            .strip_prefix("http://")
            .is_some_and(|auth| {
                auth.ends_with(&format!(":{port}")) && loopback_authority(auth, port)
            }),
    }
}

/// `127.0.0.1`, `localhost` or `[::1]`, optionally with this console's
/// port, and nothing else.
fn loopback_authority(auth: &str, port: u16) -> bool {
    let auth = auth.to_ascii_lowercase();
    let (host, p) = match auth.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() && !p.contains(']') => (h, Some(p)),
        _ => (auth.as_str(), None),
    };
    matches!(host, "127.0.0.1" | "localhost" | "[::1]") && p.is_none_or(|p| p == port.to_string())
}

/// First value of a header, trimmed; names compare case-insensitively.
/// Only the head is searched, never a body line that looks like a header.
fn header_value<'a>(headers: &'a str, want: &str) -> Option<&'a str> {
    let head = headers.split("\r\n\r\n").next().unwrap_or("");
    head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case(want)
            .then_some(value.trim())
    })
}

/// Handle a POSTed action form. Reuses the exact store methods the CLI
/// verbs call, so the two surfaces cannot drift (#138). The route sits
/// behind the same token check as every other `/api/*` call.
fn dash_action(
    store: &mut Store,
    target: &str,
    body: &str,
    stream: &mut TcpStream,
) -> Result<(), Error> {
    let fields = parse_form(body);
    let field = |k: &str| {
        fields
            .iter()
            .find(|(name, _)| name == k)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    let action = field("action");
    let id = field("id");
    if id.trim().is_empty() {
        return write_res(
            stream,
            "400 Bad Request",
            "text/plain; charset=utf-8",
            b"missing id",
        )
        .map_err(Error::from);
    }
    let outcome = match action.as_str() {
        "resolve-promote" => store
            .resolve(&id, anamn_core::store::ResolvePreference::Promote)
            .map(|_| ()),
        "resolve-keep" => store
            .resolve(&id, anamn_core::store::ResolvePreference::KeepCurrent)
            .map(|_| ()),
        "promote" => store.promote(&id),
        "unpromote" => store.unpromote(&id),
        "drop" => store.tombstone(&id),
        other => {
            let msg = format!("unknown action {other:?}");
            return write_res(
                stream,
                "400 Bad Request",
                "text/plain; charset=utf-8",
                msg.as_bytes(),
            )
            .map_err(Error::from);
        }
    };
    match outcome {
        Ok(()) => {
            if target.contains("json") {
                let report = serde_json::json!({"ok": true, "action": action, "id": id});
                write_res(
                    stream,
                    "200 OK",
                    "application/json",
                    report.to_string().as_bytes(),
                )
                .map_err(Error::from)
            } else {
                // 303 so the browser re-GETs the dashboard after a write.
                write_res_with(
                    stream,
                    "303 See Other",
                    "text/plain; charset=utf-8",
                    b"done",
                    "Location: /\r\n",
                )
                .map_err(Error::from)
            }
        }
        Err(e) => {
            let status = match e {
                Error::NotFound(_) => "404 Not Found",
                Error::Invalid(_) => "400 Bad Request",
                _ => "500 Internal Server Error",
            };
            let msg = format!("error: {e}");
            write_res(stream, status, "text/plain; charset=utf-8", msg.as_bytes())
                .map_err(Error::from)
        }
    }
}

/// Fresh per-response CSP nonce: 128 random bits, hex.
fn script_nonce() -> Result<String, Error> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|e| Error::Invalid(format!("dash: no randomness for the page nonce: {e}")))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// JSON safe inside an inline `<script>`: no `</script>`, no comment or
/// CDATA openers, no JS line terminators (#381).
fn script_json(v: &serde_json::Value) -> String {
    v.to_string()
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

fn page(store: &Store, q: &str, nonce: &str) -> Result<String, Error> {
    let items: Vec<Memory> = if q.trim().is_empty() {
        store.list_live()?.into_iter().take(100).collect()
    } else {
        store.search(q)?
    };
    let review =
        anamn_core::maintain::review_candidates(store, anamn_core::store::now_secs(), 90 * 86_400)
            .unwrap_or_default();
    let conflicts = store.all_open_conflicts().unwrap_or_default();
    let sync_url = store
        .sync_url()
        .unwrap_or_default()
        .unwrap_or_else(|| "(local only)".to_string());
    let dev_id = store.device_id().unwrap_or_else(|_| "unknown".to_string());

    let mut rows = String::new();
    let mut initial_nodes = Vec::new();
    let mut initial_links = Vec::new();

    for m in &items {
        let links = store.neighbors(&m.id).unwrap_or_default();
        let link_texts: Vec<String> = links
            .iter()
            .map(|n| format!("{} [{}]", esc(&n.id), n.relation.name()))
            .collect();
        let link_line = if links.is_empty() {
            String::new()
        } else {
            format!(
                " <small class=\"card-links\">linked: {} (<a href=\"/api/graph?id={}\" class=\"graph-link\" data-id=\"{}\">graph</a>)</small>",
                link_texts.join(", "),
                esc(&m.id),
                esc(&m.id)
            )
        };
        let facets_html = m
            .facets
            .iter()
            .map(|f| {
                let cls = match f.as_str() {
                    "project" => "badge-project",
                    "user" => "badge-user",
                    "convention" => "badge-convention",
                    "tech" => "badge-tech",
                    "failure" => "badge-failure",
                    _ => "badge-default",
                };
                format!("<span class=\"badge {}\">{}</span>", cls, esc(f))
            })
            .collect::<Vec<_>>()
            .join(" ");

        let tags_html = m
            .tags
            .iter()
            .map(|t| format!("<span class=\"tag-pill\">#{}</span>", esc(t)))
            .collect::<Vec<_>>()
            .join(" ");

        rows.push_str(&format!(
            "<li class=\"memory-card\" data-id=\"{}\" data-facets=\"{}\" data-tags=\"{}\">\
<div class=\"card-header\"><div class=\"card-badges\">{} {}</div>\
<div class=\"card-meta\"><span class=\"card-ver\">v{}</span>\
<a href=\"/api/memory/{}\" class=\"card-id\"><code>{}</code></a>\
<a href=\"/api/history/{}\" class=\"hist-link\" data-id=\"{}\">history</a></div></div>\
<pre class=\"card-body\">{}</pre>\
<div class=\"card-footer\">{}<button class=\"copy-btn\" data-copy=\"{}\">copy id</button></div></li>",
            esc(&m.id),
            esc(&m.facets.join(" ")),
            esc(&m.tags.join(" ")),
            facets_html,
            tags_html,
            m.version,
            esc(&m.id),
            esc(&m.id),
            esc(&m.id),
            esc(&m.id),
            esc(&m.body),
            link_line,
            esc(&m.id),
        ));

        let facet_primary = m
            .facets
            .first()
            .cloned()
            .unwrap_or_else(|| "project".to_string());
        initial_nodes.push(serde_json::json!({
            "id": m.id,
            "facet": facet_primary,
            "label": m.body.chars().take(28).collect::<String>()
        }));
        for n in &links {
            initial_links.push(serde_json::json!({
                "from": m.id,
                "to": n.id,
                "rel": n.relation.name()
            }));
        }
    }

    let mut review_rows = String::new();
    for c in review.iter().take(50) {
        review_rows.push_str(&format!(
            "<li class=\"review-card\"><div class=\"card-header\"><a href=\"/api/memory/{}\" class=\"card-id\"><code>{}</code></a>\
<span class=\"badge badge-convention\">{:?}</span></div><p class=\"review-detail\">{}</p><form method='post' action='/api/action'><input type='hidden' name='action' value='drop'><input type='hidden' name='id' value='{}'><button type='submit'>drop</button></form></li>",
            esc(&c.memory_id),
            esc(&c.memory_id),
            c.reason,
            esc(&c.detail),
            esc(&c.memory_id)
        ));
    }

    let mut conflict_rows = String::new();
    if conflicts.is_empty() {
        conflict_rows.push_str("<p class=\"empty-msg\">✓ No open conflicts. Store is healthy.</p>");
    } else {
        for c in &conflicts {
            conflict_rows.push_str(&format!(
                "<li class=\"conflict-card\"><div class=\"card-header\"><span class=\"badge badge-failure\">conflict</span>\
<code>{}</code></div><p>Target Memory: <code>{}</code> (at version {})</p>\
<pre class=\"card-body\">{}</pre>\
<div class='actions'><form method='post' action='/api/action'><input type='hidden' name='action' value='resolve-promote'><input type='hidden' name='id' value='{}'><button type='submit'>promote attempt</button></form><form method='post' action='/api/action'><input type='hidden' name='action' value='resolve-keep'><input type='hidden' name='id' value='{}'><button type='submit'>keep current</button></form></div></li>",
                esc(&c.id),
                esc(&c.memory_id),
                c.current_version,
                esc(&c.body),
                esc(&c.id),
                esc(&c.id),
            ));
        }
    }

    let graph_data_json = script_json(&serde_json::json!({
        "nodes": initial_nodes,
        "links": initial_links
    }));

    Ok(format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>anamn dashboard</title>
<style>
:root {{
  --bg: #0f172a;
  --surface: #1e293b;
  --surface-alt: #293548;
  --border: #334155;
  --text: #f8fafc;
  --text-muted: #94a3b8;
  --primary: #38bdf8;
  --primary-hover: #0ea5e9;
  --success: #10b981;
  --warning: #f59e0b;
  --danger: #ef4444;
  --font: system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
  --font-mono: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
}}
:root[data-theme="light"] {{
  --bg: #f8fafc;
  --surface: #ffffff;
  --surface-alt: #f1f5f9;
  --border: #e2e8f0;
  --text: #0f172a;
  --text-muted: #64748b;
  --primary: #0284c7;
  --primary-hover: #0369a1;
}}
* {{ box-sizing: border-box; margin: 0; padding: 0; }}
body {{ font-family: var(--font); background: var(--bg); color: var(--text); line-height: 1.5; min-height: 100vh; display: flex; flex-direction: column; }}
header {{ background: var(--surface); border-bottom: 1px solid var(--border); padding: 0.75rem 1.5rem; display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: 1rem; position: sticky; top: 0; z-index: 100; }}
.brand {{ display: flex; align-items: center; gap: 0.75rem; }}
.logo {{ font-size: 1.25rem; font-weight: 800; letter-spacing: -0.03em; color: var(--primary); text-decoration: none; }}
.status-pill {{ font-size: 0.75rem; font-family: var(--font-mono); padding: 0.2rem 0.5rem; border-radius: 9999px; background: rgba(16,185,129,0.15); color: var(--success); display: flex; align-items: center; gap: 0.35rem; }}
.pulse-dot {{ width: 6px; height: 6px; border-radius: 50%; background: currentColor; }}
.nav-links {{ display: flex; align-items: center; gap: 0.4rem; font-size: 0.85rem; }}
.nav-tab {{ background: none; border: 1px solid transparent; color: var(--text-muted); padding: 0.35rem 0.75rem; border-radius: 6px; cursor: pointer; font-weight: 500; transition: all 0.15s; }}
.nav-tab:hover {{ color: var(--text); background: var(--surface-alt); }}
.nav-tab.active {{ color: var(--primary); background: rgba(56,189,248,0.1); border-color: rgba(56,189,248,0.3); }}
.actions {{ display: flex; align-items: center; gap: 0.5rem; }}
button.theme-btn, button.stop-btn, button.copy-btn {{ font-size: 0.75rem; padding: 0.3rem 0.6rem; border-radius: 6px; cursor: pointer; border: 1px solid var(--border); background: var(--surface); color: var(--text-muted); transition: all 0.15s; }}
button.theme-btn:hover, button.copy-btn:hover {{ background: var(--surface-alt); color: var(--text); }}
button.stop-btn {{ border-color: rgba(239,68,68,0.4); color: var(--danger); background: none; text-decoration: underline; }}
button.stop-btn:hover {{ background: rgba(239,68,68,0.15); }}
main {{ max-width: 64rem; width: 100%; margin: 0 auto; padding: 1.5rem 1rem; flex: 1; }}
.view-panel {{ display: none; }}
.view-panel.active {{ display: block; }}
.search-box {{ margin-bottom: 1rem; display: flex; gap: 0.5rem; }}
.search-input {{ flex: 1; background: var(--surface); border: 1px solid var(--border); color: var(--text); padding: 0.6rem 1rem; border-radius: 8px; font-size: 0.95rem; outline: none; }}
.search-input:focus {{ border-color: var(--primary); box-shadow: 0 0 0 2px rgba(56,189,248,0.2); }}
.facet-chips {{ display: flex; flex-wrap: wrap; gap: 0.4rem; margin-bottom: 1.25rem; }}
.chip {{ font-size: 0.75rem; padding: 0.25rem 0.65rem; border-radius: 9999px; background: var(--surface); border: 1px solid var(--border); color: var(--text-muted); cursor: pointer; transition: all 0.15s; }}
.chip:hover, .chip.active {{ background: var(--surface-alt); color: var(--text); border-color: var(--text-muted); }}
.chip.active {{ border-color: var(--primary); color: var(--primary); }}
.memory-list, .review-list, .conflict-list {{ list-style: none; display: flex; flex-direction: column; gap: 0.75rem; }}
.memory-card, .review-card, .conflict-card {{ background: var(--surface); border: 1px solid var(--border); border-radius: 8px; padding: 1rem; }}
.card-header {{ display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: 0.5rem; margin-bottom: 0.5rem; font-size: 0.8rem; }}
.card-badges {{ display: flex; align-items: center; gap: 0.4rem; flex-wrap: wrap; }}
.badge {{ font-size: 0.7rem; font-weight: 600; text-transform: uppercase; letter-spacing: 0.04em; padding: 0.15rem 0.45rem; border-radius: 4px; }}
.badge-project {{ background: rgba(59,130,246,0.15); color: #60a5fa; }}
.badge-user {{ background: rgba(168,85,247,0.15); color: #c084fc; }}
.badge-convention {{ background: rgba(245,158,11,0.15); color: #fbbf24; }}
.badge-tech {{ background: rgba(6,182,212,0.15); color: #22d3ee; }}
.badge-failure {{ background: rgba(239,68,68,0.15); color: #f87171; }}
.badge-default {{ background: var(--surface-alt); color: var(--text-muted); }}
.tag-pill {{ font-size: 0.75rem; font-family: var(--font-mono); color: var(--text-muted); }}
.card-ver {{ font-size: 0.7rem; background: var(--surface-alt); color: var(--text-muted); padding: 0.1rem 0.35rem; border-radius: 3px; }}
.card-id {{ font-family: var(--font-mono); color: var(--primary); text-decoration: none; font-weight: 600; }}
.card-id:hover {{ text-decoration: underline; }}
.card-meta {{ display: flex; align-items: center; gap: 0.6rem; }}
.card-body {{ font-size: 0.92rem; white-space: pre-wrap; word-break: break-word; background: var(--surface-alt); padding: 0.75rem; border-radius: 6px; font-family: var(--font-mono); margin-bottom: 0.5rem; border: 1px solid rgba(255,255,255,0.02); }}
.card-footer {{ display: flex; align-items: center; justify-content: space-between; font-size: 0.8rem; color: var(--text-muted); }}
.graph-container {{ width: 100%; height: 520px; background: var(--surface); border: 1px solid var(--border); border-radius: 8px; position: relative; overflow: hidden; }}
svg.graph-svg {{ width: 100%; height: 100%; }}
.modal-overlay {{ position: fixed; inset: 0; background: rgba(0,0,0,0.65); backdrop-filter: blur(2px); display: none; align-items: center; justify-content: center; z-index: 200; }}
.modal-overlay.open {{ display: flex; }}
.modal-box {{ background: var(--surface); border: 1px solid var(--border); border-radius: 12px; max-width: 48rem; width: 90%; max-height: 80vh; overflow-y: auto; padding: 1.5rem; }}
.empty-msg {{ text-align: center; color: var(--text-muted); padding: 3rem 1rem; }}
</style>
</head>
<body>
<header>
  <div class="brand">
    <a href="/" class="logo">anamn</a>
    <div class="status-pill"><span class="pulse-dot"></span>loopback only</div>
  </div>
  <nav class="nav-links" id="nav">
    <button class="nav-tab active" data-tab="memories">Memories ({})</button>
    <button class="nav-tab" data-tab="graph">Graph Explorer</button>
    <button class="nav-tab" data-tab="review">Review Queue ({})</button>
    <button class="nav-tab" data-tab="conflicts">Conflicts ({})</button>
    <button class="nav-tab" data-tab="sync">Sync Status</button>
  </nav>
  <div class="actions">
    <button class="theme-btn" id="theme-btn" title="Toggle theme">◐</button>
    <form method="post" action="/api/shutdown" style="display:inline" id="stop-form">
      <button class="stop-btn" type="submit">stop dash</button>
    </form>
  </div>
</header>
<main>
  <div id="tab-memories" class="view-panel active">
    <div class="search-box">
      <form method="get" action="/" style="display:flex;width:100%;gap:0.5rem">
        <input name="q" id="search-input" value="{}" placeholder="Search memories... (press / to focus)" class="search-input" autocomplete="off">
        <button type="submit" class="theme-btn" style="padding:0.6rem 1rem;font-weight:600">Search</button>
      </form>
    </div>
    <div class="facet-chips" id="facet-chips">
      <button class="chip active" data-facet="all">All</button>
      <button class="chip" data-facet="project">project</button>
      <button class="chip" data-facet="user">user</button>
      <button class="chip" data-facet="convention">convention</button>
      <button class="chip" data-facet="tech">tech</button>
      <button class="chip" data-facet="failure">failure</button>
    </div>
    <p style="font-size:0.8rem;color:var(--text-muted);margin-bottom:1rem">
      {} live · {} open conflicts · {} review candidates (90d) · 
      <a href="/api/memories" style="color:var(--primary)">memories</a> · 
      <a href="/api/conflicts" style="color:var(--primary)">conflicts</a> · 
      <a href="/api/review" style="color:var(--primary)">review</a> · 
      <a href="/api/maintain" style="color:var(--primary)">maintain</a>
    </p>
    <ul class="memory-list" id="memory-list">{}</ul>
  </div>

  <div id="tab-graph" class="view-panel">
    <div style="display:flex;justify-content:space-between;align-items:center;margin-bottom:0.75rem">
      <h2 style="font-size:1.1rem">Memory Relation Graph</h2>
      <small style="color:var(--text-muted)">Click a node to view connections</small>
    </div>
    <div class="graph-container" id="graph-container">
      <svg class="graph-svg" id="graph-svg"></svg>
    </div>
  </div>

  <div id="tab-review" class="view-panel">
    <h2 style="font-size:1.1rem;margin-bottom:1rem">review queue</h2>
    <p style="font-size:0.85rem;color:var(--text-muted);margin-bottom:1rem">Memories untouched for >90 days or pending maintenance:</p>
    <ul class="review-list">{}</ul>
  </div>

  <div id="tab-conflicts" class="view-panel">
    <h2 style="font-size:1.1rem;margin-bottom:1rem">Open Conflicts</h2>
    <ul class="conflict-list">{}</ul>
  </div>

  <div id="tab-sync" class="view-panel">
    <h2 style="font-size:1.1rem;margin-bottom:1rem">Sync Information</h2>
    <div class="memory-card">
      <p style="margin-bottom:0.5rem"><strong>Mailbox URL:</strong> <code>{}</code></p>
      <p style="margin-bottom:0.5rem"><strong>Local Device ID:</strong> <code>{}</code></p>
      <p style="color:var(--text-muted);font-size:0.85rem">Use <code>anamn sync now</code> to sync or <code>anamn sync invite</code> to pair a new device.</p>
    </div>
  </div>
</main>

<div class="modal-overlay" id="hist-modal">
  <div class="modal-box">
    <div style="display:flex;justify-content:space-between;align-items:center;margin-bottom:1rem">
      <h3 style="font-size:1.1rem" id="modal-title">Memory History</h3>
      <button class="theme-btn" data-close>✕ Close</button>
    </div>
    <div id="modal-content">Loading...</div>
  </div>
</div>

<script nonce="{}">
const graphData = {};
function setTab(name) {{
  document.querySelectorAll('.nav-tab').forEach(t => t.classList.toggle('active', t.dataset.tab === name));
  document.querySelectorAll('.view-panel').forEach(p => p.classList.remove('active'));
  const panel = document.getElementById('tab-' + name);
  if (panel) panel.classList.add('active');
  if (name === 'graph') renderGraph();
}}
function toggleTheme() {{
  const cur = document.documentElement.getAttribute('data-theme') || 'dark';
  const next = cur === 'dark' ? 'light' : 'dark';
  document.documentElement.setAttribute('data-theme', next);
  localStorage.setItem('anamn-theme', next);
}}
const savedTheme = localStorage.getItem('anamn-theme');
if (savedTheme) document.documentElement.setAttribute('data-theme', savedTheme);

function filterFacet(facet, chip) {{
  document.querySelectorAll('#facet-chips .chip').forEach(c => c.classList.remove('active'));
  chip.classList.add('active');
  const cards = document.querySelectorAll('.memory-card');
  cards.forEach(c => {{
    if (facet === 'all') {{ c.style.display = 'block'; return; }}
    const facets = (c.getAttribute('data-facets') || '').split(' ');
    c.style.display = facets.includes(facet) ? 'block' : 'none';
  }});
}}

document.addEventListener('keydown', e => {{
  if (e.key === '/' && document.activeElement.tagName !== 'INPUT') {{
    e.preventDefault();
    document.getElementById('search-input')?.focus();
  }}
}});

// Every control is wired here: the CSP admits no inline handlers (#381).
document.addEventListener('click', e => {{
  const t = e.target.closest('[data-tab],[data-facet],[data-copy],[data-close],#theme-btn,.hist-link,.graph-link');
  if (!t) {{
    if (e.target.id === 'hist-modal') closeModal();
    return;
  }}
  if (t.dataset.tab) setTab(t.dataset.tab);
  else if (t.dataset.facet) filterFacet(t.dataset.facet, t);
  else if (t.dataset.copy) {{
    navigator.clipboard.writeText(t.dataset.copy);
    t.textContent = 'copied!';
    setTimeout(() => {{ t.textContent = 'copy id'; }}, 1200);
  }}
  else if (t.hasAttribute('data-close')) closeModal();
  else if (t.id === 'theme-btn') toggleTheme();
  else if (t.matches('.hist-link')) {{
    e.preventDefault();
    openHistoryModal(t.getAttribute('data-id'));
  }}
  else if (t.matches('.graph-link')) {{
    e.preventDefault();
    setTab('graph');
  }}
}});
document.getElementById('stop-form').addEventListener('submit', e => {{
  if (!confirm('Stop anamn dash?')) e.preventDefault();
}});

// Memory text is only ever text here: built with textContent, never markup.
function el(tag, style, text) {{
  const n = document.createElement(tag);
  if (style) n.style.cssText = style;
  if (text !== undefined) n.textContent = text;
  return n;
}}
async function openHistoryModal(id) {{
  const modal = document.getElementById('hist-modal');
  const title = document.getElementById('modal-title');
  const content = document.getElementById('modal-content');
  title.textContent = 'History for ' + id;
  content.replaceChildren(el('p', 'color:var(--text-muted)', 'Loading versions...'));
  modal.classList.add('open');
  try {{
    const res = await fetch('/api/history/' + encodeURIComponent(id));
    const data = await res.json();
    if (!data.versions) {{ content.replaceChildren(el('p', '', 'No history found.')); return; }}
    const list = el('div', 'display:flex;flex-direction:column;gap:1rem');
    data.versions.forEach(v => {{
      const meta = el('div', 'display:flex;justify-content:space-between;margin-bottom:0.5rem;font-size:0.8rem;color:var(--text-muted)');
      const left = el('span');
      left.append(el('strong', '', 'v' + v.version));
      if (v.tombstone) left.append(' ', el('span', 'color:var(--danger)', '[TOMBSTONE]'));
      meta.append(left, el('span', '', new Date(v.created_at * 1000).toLocaleString()));
      const item = el('div', 'background:var(--surface-alt);padding:1rem;border-radius:8px');
      item.append(meta, el('pre', 'white-space:pre-wrap;font-family:var(--font-mono);font-size:0.9rem', v.body));
      list.append(item);
    }});
    content.replaceChildren(list);
  }} catch (err) {{
    content.replaceChildren(el('p', 'color:var(--danger)', 'Failed to load history: ' + err));
  }}
}}
function closeModal() {{
  document.getElementById('hist-modal').classList.remove('open');
}}

// SVG Graph renderer
function renderGraph() {{
  const svg = document.getElementById('graph-svg');
  if (!svg || !graphData.nodes || graphData.nodes.length === 0) return;
  const w = svg.clientWidth || 800;
  const h = svg.clientHeight || 520;
  svg.replaceChildren();
  const cx = w / 2;
  const cy = h / 2;
  const r = Math.min(w, h) * 0.38;
  const n = graphData.nodes.length;
  
  const nodeMap = Object.create(null);
  graphData.nodes.forEach((node, i) => {{
    const angle = (i / n) * 2 * Math.PI - (Math.PI / 2);
    nodeMap[node.id] = {{
      x: cx + r * Math.cos(angle),
      y: cy + r * Math.sin(angle),
      label: node.label,
      facet: node.facet
    }};
  }});

  // Draw links
  (graphData.links || []).forEach(l => {{
    const s = nodeMap[l.from];
    const t = nodeMap[l.to];
    if (!s || !t) return;
    const line = document.createElementNS('http://www.w3.org/2000/svg', 'line');
    line.setAttribute('x1', s.x);
    line.setAttribute('y1', s.y);
    line.setAttribute('x2', t.x);
    line.setAttribute('y2', t.y);
    line.setAttribute('stroke', 'rgba(148,163,184,0.4)');
    line.setAttribute('stroke-width', '1.5');
    svg.appendChild(line);
  }});

  // Draw nodes
  const colorMap = {{
    project: '#60a5fa',
    user: '#c084fc',
    convention: '#fbbf24',
    tech: '#22d3ee',
    failure: '#f87171'
  }};

  Object.entries(nodeMap).forEach(([id, pt]) => {{
    const g = document.createElementNS('http://www.w3.org/2000/svg', 'g');
    g.style.cursor = 'pointer';
    g.onclick = () => openHistoryModal(id);
    
    const circle = document.createElementNS('http://www.w3.org/2000/svg', 'circle');
    circle.setAttribute('cx', pt.x);
    circle.setAttribute('cy', pt.y);
    circle.setAttribute('r', '14');
    circle.setAttribute('fill', colorMap[pt.facet] || '#38bdf8');
    circle.setAttribute('stroke', '#0f172a');
    circle.setAttribute('stroke-width', '2');
    
    const text = document.createElementNS('http://www.w3.org/2000/svg', 'text');
    text.setAttribute('x', pt.x);
    text.setAttribute('y', pt.y + 24);
    text.setAttribute('text-anchor', 'middle');
    text.setAttribute('fill', 'currentColor');
    text.setAttribute('font-size', '11px');
    text.setAttribute('font-family', 'system-ui');
    text.textContent = id.substring(0, 8);
    
    g.appendChild(circle);
    g.appendChild(text);
    svg.appendChild(g);
  }});
}}
</script>
</body>
</html>"#,
        items.len(),
        review.len(),
        conflicts.len(),
        esc(q),
        items.len(),
        conflicts.len(),
        review.len(),
        rows,
        review_rows,
        conflict_rows,
        esc(&sync_url),
        esc(&dev_id),
        nonce,
        graph_data_json
    ))
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

/// `Authorization: Bearer <token>` value, case-insensitive on the header
/// name and scheme.
fn bearer_token(headers: &str) -> Option<String> {
    headers.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if !name.trim().eq_ignore_ascii_case("authorization") {
            return None;
        }
        let value = value.trim();
        let (scheme, token) = value.split_once(' ')?;
        if scheme.eq_ignore_ascii_case("bearer") && !token.trim().is_empty() {
            Some(token.trim().to_string())
        } else {
            None
        }
    })
}

/// The dash token from a `Cookie` header, when present.
fn cookie_token(headers: &str) -> Option<String> {
    headers.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if !name.trim().eq_ignore_ascii_case("cookie") {
            return None;
        }
        value.split(';').find_map(|pair| {
            let (k, v) = pair.trim().split_once('=')?;
            (k == "anamn_dash_token" && !v.is_empty()).then(|| v.to_string())
        })
    })
}

/// Outcome of reading one request.
enum Req {
    /// method, target, raw headers, body.
    Ok(String, String, String, String),
    Bad,
    TooLarge,
}

/// Read one request: method, target, raw headers, and body. The body is
/// read only up to a small cap; the dashboard action forms are tiny (#138).
fn read_req(stream: &mut TcpStream) -> Req {
    const MAX_BODY: usize = 64 * 1024;
    let mut buf = Vec::new();
    let mut tmp = [0u8; 1024];
    let mut header_end: Option<usize> = None;
    let mut want = 0usize;
    loop {
        if header_end.is_none()
            && let Some(p) = find_subslice(&buf, b"\r\n\r\n")
        {
            let head = String::from_utf8_lossy(&buf[..p]);
            want = header_content_length(&head);
            if want > MAX_BODY {
                return Req::TooLarge;
            }
            header_end = Some(p + 4);
        }
        if let Some(end) = header_end
            && buf.len() >= end + want
        {
            break;
        }
        if buf.len() > MAX_BODY + 8192 {
            return Req::TooLarge;
        }
        let n = match stream.read(&mut tmp) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        buf.extend_from_slice(&tmp[..n]);
    }
    let text = String::from_utf8_lossy(&buf).to_string();
    let Some(line) = text.lines().next() else {
        return Req::Bad;
    };
    let mut parts = line.split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return Req::Bad;
    };
    let method = method.to_string();
    let target = target.to_string();
    let body = match header_end {
        Some(end) => {
            if buf.len() < end + want {
                // The client promised more than it sent: refuse rather
                // than run an action on a truncated form.
                return Req::Bad;
            }
            // Slice exactly the declared body; anything after it is a
            // pipelined request and must not leak into the form.
            String::from_utf8_lossy(&buf[end..end + want]).to_string()
        }
        None => String::new(),
    };
    Req::Ok(method, target, text, body)
}

/// First index of `needle` in `hay`.
fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// `Content-Length` from a raw header block, case-insensitive.
fn header_content_length(head: &str) -> usize {
    head.lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.eq_ignore_ascii_case("content-length") {
                value.trim().parse().ok()
            } else {
                None
            }
        })
        .unwrap_or(0)
}

/// Parse an `application/x-www-form-urlencoded` body.
fn parse_form(body: &str) -> Vec<(String, String)> {
    body.split('&')
        .filter(|p| !p.is_empty())
        .filter_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            Some((url_decode(k), url_decode(v)))
        })
        .collect()
}

fn query_param(target: &str, key: &str) -> Option<String> {
    let q = target.split_once('?')?.1;
    for pair in q.split('&') {
        let (k, v) = pair.split_once('=')?;
        if k == key {
            return Some(url_decode(v));
        }
    }
    None
}

fn url_decode(s: &str) -> String {
    let s = s.replace('+', " ");
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(v) =
                u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn write_res(
    stream: &mut TcpStream,
    status: &str,
    ctype: &str,
    body: &[u8],
) -> std::io::Result<()> {
    write_res_with(stream, status, ctype, body, "")
}

/// Policy for every response but the page: nothing loads, nothing frames
/// it. The page sends its own, with a per-response script nonce (#381).
const LOCKED_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

/// Like [`write_res`], plus caller-supplied header lines (already CRLF
/// terminated): the token cookie redirect and the page's own CSP.
fn write_res_with(
    stream: &mut TcpStream,
    status: &str,
    ctype: &str,
    body: &[u8],
    extra_headers: &str,
) -> std::io::Result<()> {
    let csp = if extra_headers.contains("Content-Security-Policy:") {
        String::new()
    } else {
        format!("Content-Security-Policy: {LOCKED_CSP}\r\n")
    };
    let hdr = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\n{csp}{extra_headers}\r\n",
        body.len()
    );
    stream.write_all(hdr.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}
