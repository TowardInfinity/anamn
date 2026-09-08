//! WP22: dead HTTP mailbox and 429 keep the local outbox.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use anamn_core::store::{NewMemory, Store, WriteResult};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn tmp_db(tag: &str) -> std::path::PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "anamn-http-{}-{}-{}.db",
        std::process::id(),
        n,
        tag
    ))
}

fn remember(store: &mut Store, body: &str) {
    match store
        .remember(NewMemory {
            body: body.to_string(),
            facets: vec!["project".to_string()],
            ..Default::default()
        })
        .expect("remember")
    {
        WriteResult::Created(_) => {}
        WriteResult::Conflict(_) => panic!("conflict"),
    }
}

fn serve(status: u16, body: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    thread::spawn(move || {
        if let Ok((mut s, _)) = listener.accept() {
            let mut buf = [0u8; 2048];
            let _ = s.read(&mut buf);
            let resp = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    format!("http://{addr}")
}

#[test]
fn dead_url_keeps_outbox() {
    let path = tmp_db("dead");
    let mut store = Store::open(&path, "wp22-key").expect("open");
    remember(&mut store, "dead url keeps outbox kelp");
    assert_eq!(store.outbox_pending().unwrap().len(), 1);
    let err = anamn_sync::http_sync_now(
        &mut store,
        "http://127.0.0.1:1",
        "tok",
        "mailbox-key-wp22",
    )
    .expect_err("dead url");
    assert!(err.to_string().contains("http"), "{err}");
    assert_eq!(store.outbox_pending().unwrap().len(), 1);
    drop(store);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn http_429_keeps_outbox() {
    let path = tmp_db("429");
    let mut store = Store::open(&path, "wp22-key").expect("open");
    remember(&mut store, "quota exceeded keeps outbox");
    let url = serve(
        429,
        r#"{"ok":false,"error":{"code":"quota-exceeded","message":"x"}}"#,
    );
    let err = anamn_sync::http_sync_now(&mut store, &url, "tok", "mailbox-key-wp22")
        .expect_err("429");
    assert!(
        err.to_string().contains("quota") || err.to_string().contains("429") || err.to_string().contains("sync-deferred"),
        "{err}"
    );
    assert_eq!(store.outbox_pending().unwrap().len(), 1);
    drop(store);
    let _ = std::fs::remove_file(&path);
}
