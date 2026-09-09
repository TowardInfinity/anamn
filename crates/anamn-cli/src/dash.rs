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
        rows.push_str(&format!(
            "<li><a href=\"/api/memory/{}\"><code>{}</code></a> {} <small>{}</small><pre>{}</pre></li>",
            esc(&m.id),
            esc(&m.id),
            esc(&m.facets.join(",")),
            esc(&m.tags.join(",")),
            esc(&m.body),
        ));
    }
    Ok(format!(
        "<!doctype html><html><head><meta charset=utf-8><title>anamn</title>\
<style>body{{font:16px/1.4 system-ui;max-width:52rem;margin:2rem auto;padding:0 1rem}}\
pre{{white-space:pre-wrap;background:#f4f4f4;padding:.6rem}}code{{font-size:.9em}}</style>\
</head><body><h1>anamn</h1><p>loopback only. same key as the CLI.</p>\
<form method=get action=/><input name=q value=\"{}\" placeholder=search> <button>search</button></form>\
<p>{} live</p><ul>{}</ul></body></html>",
        esc(q),
        items.len(),
        rows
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
