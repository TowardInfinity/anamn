//! Local dashboard. Binds loopback only. Same store key as the CLI.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

use anamn_core::store::{Error, Memory, Store};

pub fn serve(store: &Store, bind: &str, port: u16, json: bool) -> Result<(), Error> {
    let host = loopback_host(bind)?;
    let listener = TcpListener::bind((host, port)).map_err(Error::from)?;
    let addr = listener.local_addr().map_err(Error::from)?;
    if !addr.ip().is_loopback() {
        return Err(Error::Invalid(format!(
            "dash: refused non-loopback bind {}",
            addr.ip()
        )));
    }
    let url = format!("http://{addr}");
    if json {
        println!(
            "{}",
            serde_json::json!({
                "ok": true,
                "schema": anamn_core::store::SCHEMA_VERSION,
                "data": { "url": url, "bind": addr.ip().to_string(), "port": addr.port() }
            })
        );
    } else {
        println!("anamn dash {url} (loopback only; Ctrl-C to stop)");
    }
    let _ = std::io::stdout().flush();
    for incoming in listener.incoming() {
        let mut stream = match incoming {
            Ok(s) => s,
            Err(_) => continue,
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        if let Err(e) = handle(store, &mut stream) {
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

fn loopback_host(bind: &str) -> Result<&'static str, Error> {
    match bind {
        "127.0.0.1" | "localhost" => Ok("127.0.0.1"),
        "::1" => Ok("::1"),
        other => Err(Error::Invalid(format!(
            "dash: bind {other} refused; only 127.0.0.1, localhost, or ::1"
        ))),
    }
}

fn handle(store: &Store, stream: &mut TcpStream) -> Result<(), Error> {
    let (method, target) = match read_req(stream) {
        Some(v) => v,
        None => {
            let _ = write_res(
                stream,
                "400 Bad Request",
                "text/plain; charset=utf-8",
                b"bad request",
            );
            return Ok(());
        }
    };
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
            let html = page(store, &q)?;
            let _ = write_res(
                stream,
                "200 OK",
                "text/html; charset=utf-8",
                html.as_bytes(),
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

fn page(store: &Store, q: &str) -> Result<String, Error> {
    let items: Vec<Memory> = if q.trim().is_empty() {
        store.list_live()?.into_iter().take(100).collect()
    } else {
        store.search(q)?
    };
    let mut rows = String::new();
    for m in &items {
        let links = store
            .neighbors(&m.id)
            .unwrap_or_default()
            .iter()
            .map(|n| format!("{} [{}]", esc(&n.id), n.relation.name()))
            .collect::<Vec<_>>()
            .join(", ");
        let link_line = if links.is_empty() {
            String::new()
        } else {
            format!(
                " <small>linked: {} (<a href=\"/api/graph?id={}\">graph</a>)</small>",
                links,
                esc(&m.id)
            )
        };
        rows.push_str(&format!(
            "<li><a href=\"/api/memory/{}\"><code>{}</code></a> <a href=\"/api/history/{}\">history</a> {} <small>{}</small>{}<pre>{}</pre></li>",
            esc(&m.id),
            esc(&m.id),
            esc(&m.id),
            esc(&m.facets.join(",")),
            esc(&m.tags.join(",")),
            link_line,
            esc(&m.body),
        ));
    }
    let review =
        anamn_core::maintain::review_candidates(store, anamn_core::store::now_secs(), 90 * 86_400)
            .unwrap_or_default();
    let mut review_rows = String::new();
    for c in review.iter().take(20) {
        review_rows.push_str(&format!(
            "<li><code>{}</code> {} <small>{}</small></li>",
            esc(&c.memory_id),
            esc(&format!("{:?}", c.reason)),
            esc(&c.detail)
        ));
    }
    let conflicts = store.all_open_conflicts().unwrap_or_default();
    Ok(format!(
        "<!doctype html><html><head><meta charset=utf-8><title>anamn</title>\
<style>body{{font:16px/1.4 system-ui;max-width:52rem;margin:2rem auto;padding:0 1rem}}\
pre{{white-space:pre-wrap;background:#f4f4f4;padding:.6rem}}code{{font-size:.9em}}</style>\
</head><body><h1>anamn</h1><p>loopback only. same key as the CLI. \
<a href=\"/api/memories\">memories</a> · <a href=\"/api/conflicts\">conflicts</a> · \
<a href=\"/api/review\">review</a> · <a href=\"/api/maintain\">maintain</a></p>\
<form method=get action=/><input name=q value=\"{}\" placeholder=search> <button>search</button></form>\
<p>{} live · {} open conflicts · {} review candidates (90d)</p><ul>{}</ul>\
<h2>review queue</h2><ul>{}</ul></body></html>",
        esc(q),
        items.len(),
        conflicts.len(),
        review.len(),
        rows,
        review_rows
    ))
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

fn read_req(stream: &mut TcpStream) -> Option<(String, String)> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 1024];
    loop {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 8192 {
            break;
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let line = text.lines().next()?;
    let mut parts = line.split_whitespace();
    Some((parts.next()?.to_string(), parts.next()?.to_string()))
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
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) =
                u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16)
            {
                out.push(v);
                i += 3;
                continue;
            }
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
    let hdr = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\n\r\n",
        body.len()
    );
    stream.write_all(hdr.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}
