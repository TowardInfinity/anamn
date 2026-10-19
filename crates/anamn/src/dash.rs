//! Local dashboard. Binds loopback only. Same store key as the CLI.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

use anamn_core::store::{Error, LinkDirection, Memory, Store};

/// Memories per page, in the list and on `/api/memories` by default.
const PAGE_SIZE: usize = 100;

/// An unpushed write older than this marks sync stale (#382): with sync on,
/// something should have pushed it within a day.
pub const SYNC_STALE_AFTER_SECS: i64 = 24 * 3600;

/// What the read-only health panel needs that the store does not know: the
/// store path and the name of the key source, exactly as `doctor` gets them.
pub struct Health<'a> {
    pub db_path: &'a std::path::Path,
    pub key_source: &'a str,
}

pub fn serve(
    store: &mut Store,
    bind: &str,
    port: u16,
    json: bool,
    token: Option<String>,
    admin: bool,
    health: Health<'_>,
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
                    // `--admin` (#384): the console's own token may sync,
                    // invite and revoke; otherwise it writes, as before.
                    if admin {
                        anamn_core::store::Scope::Admin
                    } else {
                        anamn_core::store::Scope::Write
                    },
                    anamn_core::store::token::ALIAS_TTL_SECS,
                )
                .map_err(|e| Error::Invalid(format!("dash: cannot register --token: {e}")))?,
        ),
        None => None,
    };
    // A reused value keeps its row's scope, so `--admin` with a value first
    // registered as `write` would print a console whose every admin action
    // 403s. Refuse it up front (#384 review).
    if admin
        && let Some(a) = alias.as_ref()
        && a.scope != anamn_core::store::Scope::Admin
    {
        return Err(Error::Invalid(format!(
            "dash: --admin needs an admin-scope token, but `{}` is registered with {} scope; drop --token to mint a fresh one, or revoke it with `anamn token revoke {}`",
            a.name,
            a.scope.name(),
            a.name
        )));
    }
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
        if let Err(e) = handle(
            store,
            &mut stream,
            token.as_deref(),
            admin,
            addr.port(),
            &health,
        ) {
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
    admin_console: bool,
    port: u16,
    health: &Health<'_>,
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
        let path = cookie_redirect(&target);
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
    // Admin actions (#384): sync now, invite to a file, revoke. They need
    // an admin-scope credential, which only `dash --admin` registers, so a
    // token-less console refuses them outright.
    if let Some(action) = path
        .strip_prefix("/api/sync/")
        .filter(|a| ADMIN_ACTIONS.contains(a))
    {
        if method != "POST" {
            let _ = write_res(
                stream,
                "405 Method Not Allowed",
                "text/plain; charset=utf-8",
                b"POST only",
            );
            return Ok(());
        }
        // Both the flag and the scope: an admin token handed to a plain
        // console does not turn it into an admin one (#384 review).
        let refusal = match auth_record.as_ref() {
            None => {
                Some("forbidden: admin actions need a console started with `anamn dash --admin`")
            }
            Some(_) if !admin_console => {
                Some("forbidden: admin actions need a console started with `anamn dash --admin`")
            }
            Some(a) if a.scope != anamn_core::store::Scope::Admin => Some(
                "forbidden: this action requires admin scope (start the console with `anamn dash --admin`)",
            ),
            Some(_) => None,
        };
        if let Some(msg) = refusal {
            let _ = write_res(
                stream,
                "403 Forbidden",
                "text/plain; charset=utf-8",
                msg.as_bytes(),
            );
            return Ok(());
        }
        if !same_origin_post(&headers, port) {
            let _ = write_res(
                stream,
                "403 Forbidden",
                "text/plain; charset=utf-8",
                b"cross-origin admin action refused",
            );
            return Ok(());
        }
        return admin_action(store, action, &body, stream, health);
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
            let view = View {
                q: query_param(&target, "q").unwrap_or_default(),
                facet: query_param(&target, "facet").filter(|f| !f.is_empty()),
                page: query_param(&target, "page")
                    .and_then(|p| p.parse().ok())
                    .filter(|p| *p >= 1)
                    .unwrap_or(1),
            };
            let nonce = script_nonce()?;
            let admin = admin_console
                && auth_record
                    .as_ref()
                    .is_some_and(|a| a.scope == anamn_core::store::Scope::Admin);
            let html = page(store, &view, &nonce, admin)?;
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
            // Paged: `offset` and `limit` (default 100, at most 1000); the
            // whole live count rides in `X-Total-Count` (#382).
            let live = store.list_live()?;
            let total = live.len();
            let offset = query_param(&target, "offset")
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            let limit = query_param(&target, "limit")
                .and_then(|s| s.parse().ok())
                .unwrap_or(PAGE_SIZE)
                .min(1000);
            let items: Vec<_> = live.into_iter().skip(offset).take(limit).collect();
            let _ = write_res_with(
                stream,
                "200 OK",
                "application/json",
                serde_json::to_vec(&items)
                    .unwrap_or_else(|_| b"[]".to_vec())
                    .as_slice(),
                &format!("X-Total-Count: {total}\r\n"),
            );
        }
        "/api/facets" => {
            let rows: Vec<_> = crate::commands::profile::facet_counts(&store.list_live()?)
                .into_iter()
                .map(|(facet, count)| serde_json::json!({"facet": facet, "count": count}))
                .collect();
            let _ = write_res(
                stream,
                "200 OK",
                "application/json",
                serde_json::Value::Array(rows).to_string().as_bytes(),
            );
        }
        "/api/sync" => {
            let body = sync_panel(store)?;
            let _ = write_res(
                stream,
                "200 OK",
                "application/json",
                body.to_string().as_bytes(),
            );
        }
        "/api/sync/devices" => {
            // The mailbox roster is a signed call to the Worker, so it is
            // fetched only when asked, never while the page renders, and a
            // failure is reported, not raised (#382).
            let body = match crate::commands::sync::roster_report(store) {
                Ok((report, note)) => serde_json::json!({
                    "available": true,
                    "mode": report["mode"],
                    "devices": report["devices"],
                    "rows": roster_rows(store, &report["devices"])?,
                    "note": note,
                }),
                Err(f) => serde_json::json!({"available": false, "reason": f.message}),
            };
            let _ = write_res(
                stream,
                "200 OK",
                "application/json",
                body.to_string().as_bytes(),
            );
        }
        "/api/doctor" => {
            // `doctor --json` with nothing rebuilt and no LLM probe at all:
            // the panel only reads, and this listener must not wait on a
            // base that does not answer (#382).
            let report = crate::doctor_report(
                health.db_path,
                store,
                health.key_source,
                None,
                false,
                false,
                crate::LlmProbe::Never,
            )?;
            let _ = write_res(
                stream,
                "200 OK",
                "application/json",
                serde_json::to_vec(&report)
                    .unwrap_or_else(|_| b"{}".to_vec())
                    .as_slice(),
            );
        }
        "/api/search" => {
            let q = query_param(&target, "q").unwrap_or_default();
            let items = if q.trim().is_empty() {
                store.list_live()?.into_iter().take(PAGE_SIZE).collect()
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
            let mut drawn = std::collections::HashSet::new();
            let mut nodes = Vec::new();
            let mut edges = Vec::new();
            if let Ok(root) = store.get(&id) {
                seen.insert(root.id.clone());
                nodes.push(serde_json::json!({"id": root.id, "facets": root.facets, "version": root.version, "label": short_label(&root.body)}));
            }
            for n in &neighbors {
                // Each stored edge once, in its own direction (#382).
                let (from, to) = match n.direction {
                    LinkDirection::Out => (id.as_str(), n.id.as_str()),
                    LinkDirection::In => (n.id.as_str(), id.as_str()),
                };
                if drawn.insert((from.to_string(), to.to_string(), n.relation.name())) {
                    edges.push(
                        serde_json::json!({"from": from, "to": to, "relation": n.relation.name()}),
                    );
                }
                if seen.insert(n.id.clone()) {
                    match store.get(&n.id) {
                        Ok(m) => nodes.push(
                            serde_json::json!({"id": m.id, "facets": m.facets, "version": m.version, "label": short_label(&m.body)}),
                        ),
                        Err(_) => nodes.push(serde_json::json!({"id": n.id, "label": n.id})),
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
    // Every action answers with a receipt: what changed, under which ids.
    let done = |result: &str| serde_json::json!({"result": result, "memory": id});
    let outcome = match action.as_str() {
        "resolve-promote" => store
            .resolve(&id, anamn_core::store::ResolvePreference::Promote)
            .map(|m| serde_json::json!({"result": "resolved-promoted", "conflict": id, "memory": m.id, "version": m.version})),
        "resolve-keep" => store
            .resolve(&id, anamn_core::store::ResolvePreference::KeepCurrent)
            .map(|m| serde_json::json!({"result": "resolved-kept", "conflict": id, "memory": m.id, "version": m.version})),
        "promote" => store.promote(&id).map(|()| done("promoted")),
        "unpromote" => store.unpromote(&id).map(|()| done("unpromoted")),
        "drop" => store.tombstone(&id).map(|()| done("dropped")),
        "accept-proposal" => crate::commands::maintain::accept_proposal(store, &id),
        "reject-proposal" => crate::commands::maintain::reject_proposal(store, &id),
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
        Ok(receipt) => {
            if target.contains("json") {
                let report =
                    serde_json::json!({"ok": true, "action": action, "id": id, "receipt": receipt});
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

/// The `sync status --json` report plus what the panel adds (#382): the
/// age of the oldest unpushed write, whether that makes sync stale, and the
/// devices this store has seen write. Local only, so it works offline.
fn sync_panel(store: &Store) -> Result<serde_json::Value, Error> {
    let mut report =
        crate::commands::sync::status_report(store).map_err(|f| Error::Invalid(f.message))?;
    let now = anamn_core::store::now_secs();
    let oldest_pending_at = store.outbox_pending()?.iter().map(|e| e.created_at).min();
    let enabled = report["enabled"] == true;
    report["oldest_pending_at"] = serde_json::json!(oldest_pending_at);
    report["stale"] = serde_json::json!(sync_stale(enabled, oldest_pending_at, now));
    report["stale_after_secs"] = serde_json::json!(SYNC_STALE_AFTER_SECS);
    report["now"] = serde_json::json!(now);
    report["devices_seen"] =
        serde_json::to_value(store.devices_seen()?).unwrap_or_else(|_| serde_json::json!([]));
    Ok(report)
}

/// The sync tab, from [`sync_panel`]: every value escaped, no credential in
/// it (the report carries only whether credentials are stored).
fn sync_html(r: &serde_json::Value, admin: bool) -> String {
    if let Some(e) = r["error"].as_str() {
        return format!(
            "<div class=\"panel\"><p class=\"warn\">sync status unavailable: {}</p></div>",
            esc(e)
        );
    }
    let now = r["now"].as_i64().unwrap_or(0);
    let ago = |at: &serde_json::Value| match at.as_i64() {
        Some(t) => format!("{} ago", crate::commands::doctor::ago(now, t)),
        None => "never".to_string(),
    };
    let s = |v: &serde_json::Value| esc(v.as_str().unwrap_or("(none)"));
    let enabled = r["enabled"] == true;
    let stale_hours = r["stale_after_secs"].as_i64().unwrap_or(0) / 3600;
    // Admin controls only for an admin-scope request (#384); the routes
    // check the scope again, so hiding them is a courtesy, not the guard.
    let admin_panel = if admin {
        "<div class=\"panel\"><h3>Admin</h3>\
<p style=\"font-size:0.85rem;color:var(--text-muted);margin-bottom:0.5rem\">This console holds an admin token. Each action asks first, and talks to the mailbox.</p>\
<button class=\"theme-btn\" id=\"sync-now-btn\">sync now</button>\
<div style=\"margin-top:0.8rem\"><label for=\"invite-for\">invite a device (its id, from <code>anamn sync status</code> there):</label> \
<input id=\"invite-for\" maxlength=\"64\" style=\"font-family:var(--font-mono)\"> \
<button class=\"theme-btn\" id=\"invite-btn\">write invite file</button></div>\
<p style=\"font-size:0.8rem;color:var(--text-muted);margin-top:0.4rem\">The invite holds the mailbox key, so it goes to a <code>0600</code> file, never to this page. Revoke a device from the roster above.</p>\
<div id=\"admin-out\" style=\"margin-top:0.6rem\"></div></div>"
            .to_string()
    } else {
        "<p style=\"color:var(--text-muted);font-size:0.85rem\">Sync and pairing stay in the terminal: <code>anamn sync now</code>, <code>anamn sync invite</code> (or start the console with <code>anamn dash --admin</code>).</p>".to_string()
    };
    let state = if !enabled {
        "<span class=\"warn\">off</span> — this store is local only".to_string()
    } else if r["stale"] == true {
        format!(
            "<span class=\"warn\">stale</span> — a write has waited over {stale_hours}h to be pushed; run <code>anamn sync now</code>"
        )
    } else {
        "<span class=\"ok\">on</span>".to_string()
    };
    let pending = r["pending"].as_u64().unwrap_or(0);
    let pending_line = if pending == 0 {
        "0".to_string()
    } else {
        format!("{pending} (oldest {})", ago(&r["oldest_pending_at"]))
    };
    let mut devices = String::new();
    for d in r["devices_seen"].as_array().into_iter().flatten() {
        let id = d["device_id"].as_str().unwrap_or("?");
        let me = if d["device_id"] == r["device_id"] {
            " <small>(this device)</small>"
        } else {
            ""
        };
        devices.push_str(&format!(
            "<tr><td><code>{}</code>{me}</td><td>{}</td><td>{}</td></tr>",
            esc(id),
            d["memories"],
            ago(&d["last_write_at"]),
        ));
    }
    if devices.is_empty() {
        devices.push_str("<tr><td colspan=\"3\">no memories yet</td></tr>");
    }
    format!(
        "<div class=\"panel\"><dl class=\"kv\">\
<dt>state</dt><dd>{state}</dd>\
<dt>mailbox</dt><dd>{}</dd>\
<dt>this device</dt><dd>{}</dd>\
<dt>unpushed writes</dt><dd>{pending_line}</dd>\
<dt>last remote event applied</dt><dd>{}</dd>\
<dt>mailbox credentials</dt><dd>{}</dd>\
<dt>open conflicts</dt><dd>{}</dd>\
<dt>local-only changes</dt><dd>{}</dd></dl></div>\
<div class=\"panel\"><h3>Devices seen in this store</h3>\
<table class=\"grid\"><tr><th>device</th><th>memories</th><th>newest write</th></tr>{devices}</table></div>\
<div class=\"panel\"><h3>Mailbox roster</h3>\
<p style=\"font-size:0.85rem;color:var(--text-muted);margin-bottom:0.5rem\">The allowlist lives on the mailbox, so reading it is a network call; it runs only when you ask, and the console waits for it (up to 30s).</p>\
<button class=\"theme-btn\" id=\"roster-btn\">check mailbox roster</button><div id=\"roster-out\" style=\"margin-top:0.6rem\"></div></div>\
{admin_panel}",
        if r["url"].is_string() {
            s(&r["url"])
        } else {
            "(none: local only)".to_string()
        },
        s(&r["device_id"]),
        ago(&r["last_sync_at"]),
        s(&r["mailbox_creds"]),
        r["conflicts_open"],
        if r["diverged_risk"] == true {
            "<span class=\"warn\">yes</span> — promotions, aliases or drops other replicas cannot learn"
        } else {
            "none"
        },
    )
}

/// The `/api/sync/<action>` routes that need admin scope (#384).
const ADMIN_ACTIONS: &[&str] = &["now", "invite", "revoke"];

/// A device id as the mailbox issues them: a ULID or a short label. The
/// charset keeps it safe in a file name and a query string.
fn device_id_ok(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Run one admin action. Each reuses the CLI's own sync code, so the two
/// surfaces cannot drift; a mailbox refusal is reported, not raised.
fn admin_action(
    store: &mut Store,
    action: &str,
    body: &str,
    stream: &mut TcpStream,
    health: &Health<'_>,
) -> Result<(), Error> {
    let fields = parse_form(body);
    let field = |k: &str| {
        fields
            .iter()
            .find(|(name, _)| name == k)
            .map(|(_, v)| v.trim().to_string())
            .unwrap_or_default()
    };
    let bad = |stream: &mut TcpStream, msg: &str| {
        write_res(
            stream,
            "400 Bad Request",
            "text/plain; charset=utf-8",
            msg.as_bytes(),
        )
        .map_err(Error::from)
    };
    let outcome = match action {
        "now" => crate::commands::sync::sync_once(store, &mut |w| eprintln!("anamn: warning: {w}"))
            .map(|round| round.to_json()),
        "revoke" => {
            let id = field("device_id");
            if !device_id_ok(&id) {
                return bad(stream, "invalid: device_id must be a device id");
            }
            // Never `reopen`: emptying the allowlist stays a deliberate CLI
            // step (`sync revoke --reopen-bootstrap`).
            crate::commands::sync::revoke_report(store, &id, false).map(|(report, _)| report)
        }
        "invite" => {
            let target = field("for");
            if !device_id_ok(&target) {
                return bad(
                    stream,
                    "invalid: name the device the invite is for (its id, from `anamn sync status` there)",
                );
            }
            crate::commands::sync::mint_invite_string(store, Some(&target)).and_then(
                |(invite, url)| {
                    let path = write_invite_file(health.db_path, &target, &invite).map_err(|e| {
                        crate::Failure {
                            code: "io-error".to_string(),
                            message: format!("io error: writing the invite file: {e}"),
                        }
                    })?;
                    let shown = path.display().to_string();
                    Ok(serde_json::json!({
                        "for": target,
                        "url": url,
                        "path": shown,
                        "command": format!("anamn sync accept - < {}", shell_quote(&shown)),
                        "note": "copy the file to that device (e.g. scp), run the command there, then delete both copies; it holds the mailbox key",
                    }))
                },
            )
        }
        other => {
            return bad(stream, &format!("unknown admin action {other:?}"));
        }
    };
    match outcome {
        Ok(report) => write_res(
            stream,
            "200 OK",
            "application/json",
            report.to_string().as_bytes(),
        )
        .map_err(Error::from),
        Err(f) => {
            let status = match f.code.as_str() {
                "sync-not-on" | "sync-off" | "sync-bad-url" | "sync-credentials" | "invalid"
                | "unsupported" => "400 Bad Request",
                // The mailbox said no: the last device, an unenrolled caller.
                "sync-forbidden" => "409 Conflict",
                _ => "502 Bad Gateway",
            };
            let msg = format!("error: {}", f.message);
            write_res(stream, status, "text/plain; charset=utf-8", msg.as_bytes())
                .map_err(Error::from)
        }
    }
}

/// Write an invite into `invites/` beside the store: the directory `0700`,
/// the file `0600` and new, so the string reaches no page, response or log.
fn write_invite_file(
    db_path: &std::path::Path,
    target: &str,
    invite: &str,
) -> std::io::Result<std::path::PathBuf> {
    // Absolute, so the command the page shows works from any directory.
    let store_dir = db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let dir = std::fs::canonicalize(store_dir)?.join("invites");
    match std::fs::symlink_metadata(&dir) {
        Ok(m) if !m.file_type().is_dir() => {
            return Err(std::io::Error::other(format!(
                "{} is not a plain directory",
                dir.display()
            )));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::fs::create_dir(&dir)?,
        Err(e) => return Err(e),
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        options.mode(0o600);
    }
    // A random suffix: two invites for one device in one second must not
    // collide after the mailbox has already minted the second.
    let mut salt = [0u8; 4];
    getrandom::fill(&mut salt).map_err(|e| std::io::Error::other(e.to_string()))?;
    let salt: String = salt.iter().map(|b| format!("{b:02x}")).collect();
    let path = dir.join(format!(
        "invite-{target}-{}-{salt}.txt",
        anamn_core::store::now_secs()
    ));
    let mut file = options.open(&path)?;
    let written = file
        .write_all(format!("{invite}\n").as_bytes())
        .and_then(|()| file.sync_all());
    if let Err(e) = written {
        drop(file);
        let _ = std::fs::remove_file(&path);
        return Err(e);
    }
    Ok(path)
}

/// `s` as one POSIX shell word: bare when it is plainly safe, else in
/// single quotes with any `'` closed, escaped and reopened.
fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+:@%".contains(c))
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The roster joined with what this store has seen (#384): for each
/// allowlisted device, its newest write here, so a silent one stands out.
/// The mailbox keeps no last-seen, so this is the honest local answer.
fn roster_rows(store: &Store, members: &serde_json::Value) -> Result<serde_json::Value, Error> {
    let me = store.device_id()?;
    let seen = serde_json::to_value(store.devices_seen()?).unwrap_or_default();
    let rows: Vec<_> = members
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d.as_str())
        .map(|id| {
            let local = seen
                .as_array()
                .and_then(|all| all.iter().find(|s| s["device_id"] == id));
            serde_json::json!({
                "device_id": id,
                "this_device": id == me,
                "memories": local.map(|s| s["memories"].clone()).unwrap_or(serde_json::json!(0)),
                "last_write_at": local.map(|s| s["last_write_at"].clone()).unwrap_or(serde_json::Value::Null),
            })
        })
        .collect();
    Ok(serde_json::Value::Array(rows))
}

/// Sync is stale when it is on and a write has waited longer than
/// [`SYNC_STALE_AFTER_SECS`] to be pushed.
fn sync_stale(enabled: bool, oldest_pending_at: Option<i64>, now: i64) -> bool {
    enabled && oldest_pending_at.is_some_and(|t| now - t > SYNC_STALE_AFTER_SECS)
}

/// A node or chip label: the body's first non-empty line, at most 32 chars.
fn short_label(body: &str) -> String {
    let line = body
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let mut out: String = line.chars().take(32).collect();
    if line.chars().count() > 32 {
        out.push('…');
    }
    out
}

/// Query-string escape for a value placed in a link the page builds.
fn url_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// What the index shows: a search, or a page of the live set, optionally
/// narrowed to one facet.
struct View {
    q: String,
    facet: Option<String>,
    page: usize,
}

fn page(store: &Store, view: &View, nonce: &str, admin: bool) -> Result<String, Error> {
    let q = view.q.as_str();
    let live = store.list_live()?;
    let total = live.len();
    let facet_rows = crate::commands::profile::facet_counts(&live);
    let matching: Vec<Memory> = if q.trim().is_empty() {
        live
    } else {
        store.search(q)?
    };
    let matching: Vec<Memory> = match &view.facet {
        Some(f) => matching
            .into_iter()
            .filter(|m| m.facets.iter().any(|x| x == f))
            .collect(),
        None => matching,
    };
    let shown_total = matching.len();
    let pages = shown_total.div_ceil(PAGE_SIZE).max(1);
    let page_no = view.page.min(pages);
    let items: Vec<Memory> = matching
        .into_iter()
        .skip((page_no - 1) * PAGE_SIZE)
        .take(PAGE_SIZE)
        .collect();
    let on_page: std::collections::HashSet<&str> = items.iter().map(|m| m.id.as_str()).collect();
    let review =
        anamn_core::maintain::review_candidates(store, anamn_core::store::now_secs(), 90 * 86_400)
            .unwrap_or_default();
    let conflicts = store.all_open_conflicts().unwrap_or_default();
    let proposals = store.pending_proposals().unwrap_or_default();
    // A sync-status failure (a keystore that will not answer) must not take
    // the whole console down: the tab says so instead.
    let sync = sync_panel(store).unwrap_or_else(|e| serde_json::json!({"error": e.to_string()}));

    // Links keep the current search and facet; only the page changes.
    let mut keep = String::new();
    if !q.is_empty() {
        keep.push_str(&format!("q={}&amp;", url_encode(q)));
    }
    if let Some(f) = &view.facet {
        keep.push_str(&format!("facet={}&amp;", url_encode(f)));
    }
    let mut pager = String::new();
    if pages > 1 {
        if page_no > 1 {
            pager.push_str(&format!(
                "<a class=\"chip\" href=\"/?{keep}page={}\">← prev</a>",
                page_no - 1
            ));
        }
        pager.push_str(&format!(
            "<span class=\"pager-pos\">page {page_no} of {pages}</span>"
        ));
        if page_no < pages {
            pager.push_str(&format!(
                "<a class=\"chip\" href=\"/?{keep}page={}\">next →</a>",
                page_no + 1
            ));
        }
    }
    let count_line = if shown_total == total {
        format!("{total} live")
    } else {
        format!("{shown_total} of {total} live")
    };
    let q_keep = if q.is_empty() {
        String::new()
    } else {
        format!("q={}&amp;", url_encode(q))
    };
    let mut chips = format!(
        "<a class=\"chip{}\" href=\"/?{}\">All ({total})</a>",
        if view.facet.is_none() { " active" } else { "" },
        q_keep.trim_end_matches("&amp;"),
    );
    for (f, n) in &facet_rows {
        chips.push_str(&format!(
            "<a class=\"chip{}\" data-facet=\"{}\" href=\"/?{q_keep}facet={}\">{} ({n})</a>",
            if view.facet.as_deref() == Some(f.as_str()) {
                " active"
            } else {
                ""
            },
            esc(f),
            url_encode(f),
            esc(f),
        ));
    }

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
            "label": short_label(&m.body)
        }));
        // `neighbors()` reports a link from both ends; drawing only the
        // outgoing side draws each edge once (#382).
        for n in links
            .iter()
            .filter(|n| matches!(n.direction, LinkDirection::Out))
            .filter(|n| on_page.contains(n.id.as_str()))
        {
            initial_links.push(serde_json::json!({
                "from": m.id,
                "to": n.id,
                "rel": n.relation.name()
            }));
        }
    }

    let proposal_rows = proposal_cards(store, &proposals);
    let mut review_rows = String::new();
    for c in review.iter().take(50) {
        review_rows.push_str(&format!(
            "<li class=\"review-card\"><div class=\"card-header\"><a href=\"/api/memory/{}\" class=\"card-id\"><code>{}</code></a>\
<span class=\"badge badge-convention\">{}</span></div><p class=\"review-detail\">{}</p>{}</li>",
            esc(&c.memory_id),
            esc(&c.memory_id),
            c.reason.name(),
            esc(&c.detail),
            action_form(
                "drop",
                &c.memory_id,
                "drop",
                &format!("Drop memory {}? It is tombstoned and leaves recall.", c.memory_id),
            )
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
<div class='actions'>{}{}</div></li>",
                esc(&c.id),
                esc(&c.memory_id),
                c.current_version,
                esc(&c.body),
                action_form(
                    "resolve-promote",
                    &c.id,
                    "promote attempt",
                    &format!(
                        "Supersede memory {} with this attempt? Its current body becomes history.",
                        c.memory_id
                    ),
                ),
                action_form(
                    "resolve-keep",
                    &c.id,
                    "keep current",
                    &format!("Keep memory {} as it is and close this conflict?", c.memory_id),
                ),
            ));
        }
    }

    let sync_html = sync_html(&sync, admin);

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
.diff {{ font-size: 0.8rem; white-space: pre-wrap; background: var(--bg); border: 1px solid var(--border); border-radius: 6px; padding: 0.5rem; margin: 0.5rem 0; }}
.diff .del {{ color: #f87171; }}
.diff .add {{ color: #4ade80; }}
.diff .hunk {{ color: var(--text-muted); font-style: italic; }}
.receipt {{ border: 1px solid var(--primary); border-radius: 8px; padding: 0.75rem 1rem; margin-bottom: 1rem; font-size: 0.9rem; }}
.receipt.err {{ border-color: #f87171; }}
.actions form {{ display: inline-block; margin-right: 0.5rem; }}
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
a.chip {{ text-decoration: none; }}
.pager {{ display: flex; gap: 0.6rem; align-items: center; justify-content: center; margin-top: 1rem; font-size: 0.85rem; color: var(--text-muted); }}
.kv {{ display: grid; grid-template-columns: max-content 1fr; gap: 0.35rem 1rem; font-size: 0.88rem; }}
.kv dt {{ color: var(--text-muted); }}
.kv dd {{ font-family: var(--font-mono); word-break: break-all; }}
.warn {{ color: var(--warning); }}
.ok {{ color: var(--success); }}
table.grid {{ width: 100%; border-collapse: collapse; font-size: 0.85rem; }}
table.grid th, table.grid td {{ text-align: left; padding: 0.35rem 0.5rem; border-bottom: 1px solid var(--border); }}
table.grid th {{ color: var(--text-muted); font-weight: 500; }}
.panel {{ background: var(--surface); border: 1px solid var(--border); border-radius: 8px; padding: 1rem; margin-bottom: 1rem; }}
.panel h3 {{ font-size: 0.95rem; margin-bottom: 0.6rem; }}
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
    <button class="nav-tab" data-tab="sync">Sync{}</button>
    <button class="nav-tab" data-tab="health">Health</button>
  </nav>
  <div class="actions">
    <button class="theme-btn" id="theme-btn" title="Toggle theme">◐</button>
    <form method="post" action="/api/shutdown" style="display:inline" id="stop-form">
      <button class="stop-btn" type="submit">stop dash</button>
    </form>
  </div>
</header>
<main>
  <div id="receipt" class="receipt" role="status" hidden></div>
  <div id="tab-memories" class="view-panel active">
    <div class="search-box">
      <form method="get" action="/" style="display:flex;width:100%;gap:0.5rem">
        <input name="q" id="search-input" value="{}" placeholder="Search memories... (press / to focus)" class="search-input" autocomplete="off">
        <button type="submit" class="theme-btn" style="padding:0.6rem 1rem;font-weight:600">Search</button>
      </form>
    </div>
    <div class="facet-chips" id="facet-chips">{}</div>
    <p style="font-size:0.8rem;color:var(--text-muted);margin-bottom:1rem">
      {} · {} open conflicts · {} review candidates (90d) · 
      <a href="/api/memories" style="color:var(--primary)">memories</a> · 
      <a href="/api/conflicts" style="color:var(--primary)">conflicts</a> · 
      <a href="/api/review" style="color:var(--primary)">review</a> · 
      <a href="/api/maintain" style="color:var(--primary)">maintain</a>
    </p>
    <ul class="memory-list" id="memory-list">{}</ul>
    <div class="pager">{}</div>
  </div>

  <div id="tab-graph" class="view-panel">
    <div style="display:flex;justify-content:space-between;align-items:center;margin-bottom:0.75rem">
      <h2 style="font-size:1.1rem" id="graph-title">Links among this page's memories</h2>
      <span><small style="color:var(--text-muted)">Click a node to open it</small>
      <button class="theme-btn" id="graph-all">whole page</button></span>
    </div>
    <div class="graph-container" id="graph-container">
      <svg class="graph-svg" id="graph-svg"></svg>
    </div>
  </div>

  <div id="tab-review" class="view-panel">
    <h2 style="font-size:1.1rem;margin-bottom:0.5rem">Pending proposals ({})</h2>
    <p style="font-size:0.85rem;color:var(--text-muted);margin-bottom:1rem">What <code>settle</code> proposed from captured turns. Accept or reject one at a time; nothing changes until you do.</p>
    <ul class="review-list" id="proposal-list">{}</ul>
    <h2 style="font-size:1.1rem;margin:1.5rem 0 1rem">review queue</h2>
    <p style="font-size:0.85rem;color:var(--text-muted);margin-bottom:1rem">Memories untouched for >90 days or pending maintenance:</p>
    <ul class="review-list">{}</ul>
  </div>

  <div id="tab-conflicts" class="view-panel">
    <h2 style="font-size:1.1rem;margin-bottom:1rem">Open Conflicts</h2>
    <ul class="conflict-list">{}</ul>
  </div>

  <div id="tab-sync" class="view-panel">
    <h2 style="font-size:1.1rem;margin-bottom:1rem">Sync</h2>
    {}
  </div>

  <div id="tab-health" class="view-panel">
    <h2 style="font-size:1.1rem;margin-bottom:1rem">Health <small style="color:var(--text-muted);font-weight:400">(<code>anamn doctor</code>, read-only)</small></h2>
    <div id="health-out"><p class="empty-msg">Loading…</p></div>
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
  if (name === 'graph') renderGraph(graphData);
  if (name === 'health') loadHealth();
}}
function toggleTheme() {{
  const cur = document.documentElement.getAttribute('data-theme') || 'dark';
  const next = cur === 'dark' ? 'light' : 'dark';
  document.documentElement.setAttribute('data-theme', next);
  localStorage.setItem('anamn-theme', next);
}}
const savedTheme = localStorage.getItem('anamn-theme');
if (savedTheme) document.documentElement.setAttribute('data-theme', savedTheme);

document.addEventListener('keydown', e => {{
  if (e.key === '/' && document.activeElement.tagName !== 'INPUT') {{
    e.preventDefault();
    document.getElementById('search-input')?.focus();
  }}
}});

// Every control is wired here: the CSP admits no inline handlers (#381).
document.addEventListener('click', e => {{
  const t = e.target.closest('[data-tab],[data-copy],[data-close],[data-revoke],#theme-btn,#graph-all,#roster-btn,#sync-now-btn,#invite-btn,.hist-link,.graph-link');
  if (!t) {{
    if (e.target.id === 'hist-modal') closeModal();
    return;
  }}
  if (t.dataset.tab) setTab(t.dataset.tab);
  else if (t.dataset.copy) {{
    navigator.clipboard.writeText(t.dataset.copy);
    t.textContent = 'copied!';
    setTimeout(() => {{ t.textContent = 'copy id'; }}, 1200);
  }}
  else if (t.hasAttribute('data-close')) closeModal();
  else if (t.id === 'theme-btn') toggleTheme();
  else if (t.id === 'graph-all') {{
    document.getElementById('graph-title').textContent = "Links among this page's memories";
    renderGraph(graphData);
  }}
  else if (t.id === 'roster-btn') loadRoster(t);
  else if (t.id === 'sync-now-btn') adminPost(t, 'now', '', 'Push and pull with the mailbox now?');
  else if (t.id === 'invite-btn') {{
    const id = document.getElementById('invite-for').value.trim();
    adminPost(t, 'invite', 'for=' + encodeURIComponent(id),
      'Write an invite for ' + id + ' to a 0600 file? It holds the mailbox key.');
  }}
  else if (t.dataset.revoke) adminPost(t, 'revoke', 'device_id=' + encodeURIComponent(t.dataset.revoke),
    'Revoke ' + t.dataset.revoke + ' from the mailbox? Its pushes and pulls stop.');
  else if (t.matches('.hist-link')) {{
    e.preventDefault();
    openHistoryModal(t.getAttribute('data-id'));
  }}
  else if (t.matches('.graph-link')) {{
    e.preventDefault();
    focusGraph(t.getAttribute('data-id'));
  }}
}});
document.getElementById('stop-form').addEventListener('submit', e => {{
  if (!confirm('Stop anamn dash?')) e.preventDefault();
}});

// Every write asks first, then posts for a JSON receipt (#383). The receipt
// survives the reload that redraws the page, and is shown as text.
function receiptText(d) {{
  const r = d.receipt || {{}};
  const ids = [];
  if (r.memory) ids.push('memory ' + r.memory);
  if (r.conflict) ids.push('conflict ' + r.conflict);
  if (r.retired && r.retired.length) ids.push('retired ' + r.retired.join(', '));
  if (r.memories_changed === 0) ids.push('no memory changed');
  return d.action + ' ' + (r.proposal || d.id) + ': ' + (r.result || 'done') + (ids.length ? ' (' + ids.join('; ') + ')' : '');
}}
function showReceipt(text, err) {{
  const box = document.getElementById('receipt');
  box.textContent = text;
  box.classList.toggle('err', !!err);
  box.hidden = false;
}}
document.addEventListener('submit', async e => {{
  const f = e.target.closest('form.act-form');
  if (!f) return;
  e.preventDefault();
  if (!confirm(f.dataset.confirm || 'Apply this change?')) return;
  const tab = f.closest('.view-panel')?.id.replace('tab-', '') || 'memories';
  try {{
    const res = await fetch('/api/action?json', {{
      method: 'POST',
      headers: {{ 'Content-Type': 'application/x-www-form-urlencoded' }},
      body: new URLSearchParams(new FormData(f)),
    }});
    if (!res.ok) {{
      showReceipt('error ' + res.status + ': ' + (await res.text()), true);
      return;
    }}
    const text = receiptText(await res.json());
    try {{
      sessionStorage.setItem('anamn-receipt', JSON.stringify({{ text, tab }}));
      location.reload();
    }} catch (_) {{ showReceipt(text); }}
  }} catch (err) {{
    showReceipt('error: ' + err, true);
  }}
}});
try {{
  const saved = JSON.parse(sessionStorage.getItem('anamn-receipt') || 'null');
  if (saved) {{
    sessionStorage.removeItem('anamn-receipt');
    showReceipt(saved.text);
    if (saved.tab === 'review' || saved.tab === 'conflicts') setTab(saved.tab);
  }}
}} catch (_) {{}}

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
// One memory and its direct links, from the same route scripts use.
async function focusGraph(id) {{
  setTab('graph');
  try {{
    const res = await fetch('/api/graph?id=' + encodeURIComponent(id));
    const g = await res.json();
    const root = (g.nodes || []).find(n => n.id === id);
    document.getElementById('graph-title').textContent = 'Links of ' + (root ? root.label : id);
    renderGraph({{
      nodes: (g.nodes || []).map(n => ({{ id: n.id, facet: (n.facets || [])[0], label: n.label }})),
      links: (g.edges || []).map(l => ({{ from: l.from, to: l.to, rel: l.relation }}))
    }});
  }} catch (err) {{
    document.getElementById('graph-title').textContent = 'Graph failed to load: ' + err;
  }}
}}

function ago(now, at) {{
  if (at === null || at === undefined) return 'never';
  const d = Math.max(0, now - at);
  if (d < 60) return d + 's ago';
  if (d < 3600) return Math.floor(d / 60) + 'm ago';
  if (d < 86400) return Math.floor(d / 3600) + 'h ago';
  return Math.floor(d / 86400) + 'd ago';
}}
function kvList(pairs) {{
  const dl = el('dl');
  dl.className = 'kv';
  pairs.forEach(([k, v]) => dl.append(el('dt', '', k), el('dd', '', String(v))));
  return dl;
}}
function panel(title, ...children) {{
  const p = el('div');
  p.className = 'panel';
  if (title) p.append(el('h3', '', title));
  p.append(...children);
  return p;
}}
let healthLoaded = false;
async function loadHealth() {{
  if (healthLoaded) return;
  const out = document.getElementById('health-out');
  try {{
    const res = await fetch('/api/doctor');
    if (!res.ok) throw new Error(res.status + ' ' + await res.text());
    const d = await res.json();
    healthLoaded = true;
    const now = Math.floor(Date.now() / 1000);
    const store = kvList([
      ['db', d.db_path], ['key source', d.key_source], ['journal mode', d.journal_mode],
      ['file mode', d.file_mode], ['installed via', d.install_method],
      ['live memories', d.memories_live], ['db size', d.db_bytes + ' bytes'],
      ['versions', d.rows ? d.rows.versions : '?'], ['fts rows', d.rows ? d.rows.fts_rows : '?'],
      ['lifecycle', d.lifecycle ? ('working ' + d.lifecycle.working + ', episodic ' + d.lifecycle.episodic + ', long-term ' + d.lifecycle['long-term']) : '?']
    ]);
    const table = el('table');
    table.className = 'grid';
    const head = el('tr');
    ['harness', 'wired', 'config'].concat(['recall', 'capture', 'settle', 'cue', 'compact']).forEach(h => head.append(el('th', '', h)));
    table.append(head);
    const rows = d.harnesses || [];
    rows.forEach(h => {{
      const tr = el('tr');
      tr.append(el('td', '', h.name), el('td', h.wired ? 'color:var(--success)' : 'color:var(--warning)', h.wired ? 'yes' : 'no'),
        el('td', '', typeof h.state === 'string' ? h.state : JSON.stringify(h.state)));
      ['recall', 'capture', 'settle', 'cue', 'compact'].forEach(j => {{
        const job = (h.jobs || {{}})[j];
        if (!job) {{ tr.append(el('td', 'color:var(--text-muted)', '—')); return; }}
        const txt = !job.wired ? 'not wired' : !job.enabled ? 'off' : (job.last_at ? 'fired ' + ago(now, job.last_at) : 'wired, not fired');
        tr.append(el('td', job.wired && job.enabled ? '' : 'color:var(--text-muted)', txt));
      }});
      table.append(tr);
    }});
    if (rows.length === 0) {{
      const tr = el('tr');
      const td = el('td', '', 'no harness wired (anamn setup --install <harness>)');
      td.colSpan = 8;
      tr.append(td);
      table.append(tr);
    }}
    const llm = d.llm || {{}};
    out.replaceChildren(
      panel('Store', store),
      panel('Harness wiring', table),
      panel('LLM', el('pre', 'white-space:pre-wrap;font-family:var(--font-mono);font-size:0.8rem', JSON.stringify(llm, null, 2)))
    );
  }} catch (err) {{
    out.replaceChildren(el('p', 'color:var(--danger)', 'Health check failed: ' + err));
  }}
}}
async function loadRoster(btn) {{
  const out = document.getElementById('roster-out');
  btn.disabled = true;
  out.replaceChildren(el('p', 'color:var(--text-muted)', 'Asking the mailbox…'));
  try {{
    const r = await (await fetch('/api/sync/devices')).json();
    if (!r.available) {{ out.replaceChildren(el('p', 'color:var(--warning)', 'Unavailable: ' + r.reason)); return; }}
    if (r.note) {{ out.replaceChildren(el('p', '', r.note)); return; }}
    // Last write is what this store has seen from each device (#384); the
    // mailbox keeps no last-seen of its own.
    const admin = !!document.getElementById('sync-now-btn');
    const table = el('table', '');
    table.className = 'grid';
    const head = el('tr', '');
    ['device', 'memories here', 'newest write here'].concat(admin ? [''] : [])
      .forEach(h => head.append(el('th', '', h)));
    table.append(head);
    const now = Date.now() / 1000;
    (r.rows || []).forEach(d => {{
      const tr = el('tr', '');
      const id = el('td', 'font-family:var(--font-mono);font-size:0.85rem', d.device_id + (d.this_device ? ' (this device)' : ''));
      const seen = d.last_write_at == null ? 'none seen' : agoText(now - d.last_write_at) + ' ago';
      tr.append(id, el('td', '', String(d.memories)), el('td', '', seen));
      if (admin) {{
        const cell = el('td', '');
        const b = el('button', '', 'revoke');
        b.className = 'theme-btn';
        b.dataset.revoke = d.device_id;
        cell.append(b);
        tr.append(cell);
      }}
      table.append(tr);
    }});
    out.replaceChildren(el('p', '', (r.rows || []).length + ' device(s) on the allowlist:'), table);
  }} catch (err) {{
    out.replaceChildren(el('p', 'color:var(--danger)', 'Roster failed: ' + err));
  }} finally {{
    btn.disabled = false;
  }}
}}

function agoText(secs) {{
  if (secs < 3600) return Math.max(1, Math.round(secs / 60)) + 'm';
  if (secs < 86400) return Math.round(secs / 3600) + 'h';
  return Math.round(secs / 86400) + 'd';
}}
// One admin action (#384): confirm, POST, and show the answer as text. The
// invite answer carries only the file's path and the command, never the
// invite itself.
async function adminPost(btn, action, body, question) {{
  if (!confirm(question)) return;
  const out = document.getElementById('admin-out') || document.getElementById('roster-out');
  btn.disabled = true;
  out.replaceChildren(el('p', 'color:var(--text-muted)', 'Asking the mailbox…'));
  try {{
    const res = await fetch('/api/sync/' + action, {{
      method: 'POST',
      headers: {{'Content-Type': 'application/x-www-form-urlencoded'}},
      body
    }});
    const text = await res.text();
    if (!res.ok) {{ out.replaceChildren(el('p', 'color:var(--danger)', text)); return; }}
    const r = JSON.parse(text);
    if (action === 'invite') {{
      out.replaceChildren(
        el('p', '', 'Invite for ' + r.for + ' written to ' + r.path),
        el('pre', 'white-space:pre-wrap;font-family:var(--font-mono);font-size:0.8rem', r.command),
        el('p', 'color:var(--text-muted);font-size:0.8rem', r.note));
    }} else if (action === 'revoke') {{
      out.replaceChildren(el('p', '', (r.revoked ? 'revoked ' : 'not enrolled: ') + r.device_id));
      const roster = document.getElementById('roster-btn');
      if (roster) loadRoster(roster);
    }} else {{
      out.replaceChildren(el('p', '', 'sync now: pushed ' + r.pushed + ', pulled ' + r.pulled + ', applied ' + r.applied));
    }}
  }} catch (err) {{
    out.replaceChildren(el('p', 'color:var(--danger)', action + ' failed: ' + err));
  }} finally {{
    btn.disabled = false;
  }}
}}

function closeModal() {{
  document.getElementById('hist-modal').classList.remove('open');
}}

// SVG Graph renderer
function renderGraph(data) {{
  const svg = document.getElementById('graph-svg');
  if (!svg) return;
  svg.replaceChildren();
  if (!data.nodes || data.nodes.length === 0) return;
  const w = svg.clientWidth || 800;
  const h = svg.clientHeight || 520;
  const cx = w / 2;
  const cy = h / 2;
  const r = Math.min(w, h) * 0.38;
  const n = data.nodes.length;
  
  const nodeMap = Object.create(null);
  data.nodes.forEach((node, i) => {{
    const angle = (i / n) * 2 * Math.PI - (Math.PI / 2);
    nodeMap[node.id] = {{
      x: cx + r * Math.cos(angle),
      y: cy + r * Math.sin(angle),
      label: node.label,
      facet: node.facet
    }};
  }});

  // Draw links
  (data.links || []).forEach(l => {{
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
    text.textContent = pt.label || id;
    
    g.appendChild(circle);
    g.appendChild(text);
    svg.appendChild(g);
  }});
}}
</script>
</body>
</html>"#,
        total,
        review.len() + proposals.len(),
        conflicts.len(),
        if sync["stale"] == true { " ⚠" } else { "" },
        esc(q),
        chips,
        count_line,
        conflicts.len(),
        review.len(),
        rows,
        pager,
        proposals.len(),
        proposal_rows,
        review_rows,
        conflict_rows,
        sync_html,
        nonce,
        graph_data_json
    ))
}

/// A POST to `/api/action` that the page script confirms with `confirm`
/// before sending (#383): every write in the console asks first.
fn action_form(action: &str, id: &str, label: &str, confirm: &str) -> String {
    format!(
        "<form method='post' action='/api/action' class='act-form' data-confirm=\"{}\">\
<input type='hidden' name='action' value='{}'><input type='hidden' name='id' value='{}'>\
<button type='submit'>{}</button></form>",
        esc(confirm),
        esc(action),
        esc(id),
        esc(label)
    )
}

/// One diff line per body line, marked `-` (goes) or `+` (arrives).
fn diff_lines(out: &mut String, mark: char, body: &str) {
    let class = if mark == '-' { "del" } else { "add" };
    for line in body.lines() {
        out.push_str(&format!(
            "<span class=\"{class}\">{mark} {}</span>\n",
            esc(line)
        ));
    }
}

/// The pending settle proposals as cards, each with a before/after diff
/// of the memory text it changes (#383). Text is escaped here, never
/// handed to the page script as markup.
fn proposal_cards(store: &Store, proposals: &[anamn_core::store::PendingProposal]) -> String {
    use anamn_core::store::PendingKind;
    if proposals.is_empty() {
        return "<p class=\"empty-msg\">No pending proposals.</p>".to_string();
    }
    let body_of = |id: &str| match store.get(id) {
        Ok(m) if !m.tombstone => Some(m.body),
        _ => None,
    };
    let mut out = String::new();
    for p in proposals {
        let mut diff = String::new();
        let (kind, what) = match p.kind {
            PendingKind::Supersede => {
                let target = p.target.as_deref().unwrap_or("?");
                diff.push_str(&format!(
                    "<span class=\"hunk\">memory {} (v{})</span>\n",
                    esc(target),
                    p.target_version.map_or("?".to_string(), |v| v.to_string())
                ));
                match body_of(target) {
                    Some(b) => diff_lines(&mut diff, '-', &b),
                    None => diff.push_str(
                        "<span class=\"hunk\">(gone: accepting discards this proposal)</span>\n",
                    ),
                }
                diff_lines(&mut diff, '+', &p.body);
                (
                    "supersede",
                    format!(
                        "Supersede memory {target} with this text and retire {} captured turn(s)?",
                        p.sources.len()
                    ),
                )
            }
            PendingKind::Distil => {
                diff_lines(&mut diff, '+', &p.body);
                (
                    "distil",
                    format!(
                        "Write this fact and retire the {} captured turn(s) it came from?",
                        p.sources.len()
                    ),
                )
            }
        };
        for src in &p.sources {
            diff.push_str(&format!(
                "<span class=\"hunk\">retired turn {}</span>\n",
                esc(src)
            ));
            match body_of(src) {
                Some(b) => diff_lines(&mut diff, '-', &b),
                None => diff.push_str(
                    "<span class=\"hunk\">(gone: accepting discards this proposal)</span>\n",
                ),
            }
        }
        out.push_str(&format!(
            "<li class=\"review-card proposal-card\" data-proposal=\"{}\"><div class=\"card-header\"><code class=\"card-id\">{}</code>\
<span class=\"badge badge-convention\">{}</span></div><p class=\"review-detail\">{}</p><pre class=\"diff\">{}</pre><div class='actions'>{}{}</div></li>",
            esc(&p.id),
            esc(&p.id),
            kind,
            esc(&p.provenance),
            diff,
            action_form("accept-proposal", &p.id, "accept", &what),
            action_form(
                "reject-proposal",
                &p.id,
                "reject",
                &format!("Reject proposal {}? No memory changes.", p.id)
            ),
        ));
    }
    out
}

/// Where the cookie-setting redirect sends a page load (#394): the same
/// path and query minus `token`. A path that is not a plain absolute one
/// (`//host`, a backslash, an absolute URL) becomes `/` with the query kept,
/// so the redirect never leaves this console.
fn cookie_redirect(target: &str) -> String {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let path = if path.starts_with('/') && !path.starts_with("//") && !path.contains('\\') {
        path
    } else {
        "/"
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| !pair.is_empty() && pair.split('=').next() != Some("token"))
        .collect();
    if kept.is_empty() {
        path.to_string()
    } else {
        format!("{path}?{}", kept.join("&"))
    }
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
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_redirect_stays_local_and_drops_only_the_token() {
        assert_eq!(cookie_redirect("//evil.example/x?token=t"), "/");
        assert_eq!(cookie_redirect("/\\evil.example?token=t"), "/");
        assert_eq!(cookie_redirect("evil?token=t"), "/");
        assert_eq!(cookie_redirect("/?token=t"), "/");
        assert_eq!(cookie_redirect("/?token=t&q=x&&page=2"), "/?q=x&page=2");
        assert_eq!(cookie_redirect("/?tokenish=1&token=t"), "/?tokenish=1");
        assert_eq!(cookie_redirect("http://evil/?token=t"), "/");
        assert_eq!(cookie_redirect("//evil?q=x&token=t"), "/?q=x");
        assert_eq!(cookie_redirect("/.//evil?token=t"), "/.//evil");
        assert_eq!(cookie_redirect("/%2F%2Fevil?token=t"), "/%2F%2Fevil");
    }

    #[test]
    fn sync_is_stale_only_when_on_with_an_old_unpushed_write() {
        let now = 1_000_000;
        let old = now - SYNC_STALE_AFTER_SECS - 1;
        assert!(sync_stale(true, Some(old), now));
        assert!(!sync_stale(true, Some(now - 60), now));
        assert!(!sync_stale(true, None, now), "nothing waiting");
        assert!(!sync_stale(false, Some(old), now), "sync off is not stale");
    }

    #[test]
    fn short_label_is_the_first_nonempty_line_capped() {
        assert_eq!(short_label("\n  title here \nrest"), "title here");
        let long = "x".repeat(40);
        assert_eq!(short_label(&long), format!("{}…", "x".repeat(32)));
        assert_eq!(short_label(""), "");
    }

    #[test]
    fn shell_quote_keeps_a_path_one_word() {
        assert_eq!(shell_quote("/a/b-c_d.txt"), "/a/b-c_d.txt");
        assert_eq!(shell_quote("/Mobile Documents/x"), "'/Mobile Documents/x'");
        assert_eq!(shell_quote("/it's/$x"), "'/it'\\''s/$x'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn url_encode_escapes_everything_but_unreserved() {
        assert_eq!(url_encode("a b&c=d/é"), "a%20b%26c%3Dd%2F%C3%A9");
        assert_eq!(url_encode("tech-1_x.y~"), "tech-1_x.y~");
    }
}
