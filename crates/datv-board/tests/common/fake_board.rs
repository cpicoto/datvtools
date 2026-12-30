// SPDX-License-Identifier: GPL-3.0-or-later
//! A local fake WW7ATS board: `GET /stream.ts` (close-delimited HTTP/1.1 body) and `GET /api/status`.
#![allow(dead_code)]

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

#[derive(Clone)]
pub enum Content {
    /// Repeat these bytes forever, `chunk` bytes every `interval`.
    Loop {
        bytes: Vec<u8>,
        chunk: usize,
        interval: Duration,
    },
    /// Send these bytes once (in `chunk`s, `interval` apart), then keep the connection open, silent.
    Once {
        bytes: Vec<u8>,
        chunk: usize,
        interval: Duration,
    },
}

#[derive(Clone)]
pub struct Opts {
    pub content: Content,
    /// Close each connection after this many body bytes.
    pub drop_after: Option<usize>,
    /// Answer 401 unless `Authorization: Bearer <token>`.
    pub token: Option<String>,
    /// More simultaneous stream clients than this get 503.
    pub max_clients: Option<usize>,
    /// A new stream client makes the board close the older ones.
    pub kick_old: bool,
    /// HTTP status for /stream.ts (200 = stream).
    pub stream_status: u16,
    /// Body of /api/status (`None` = 404).
    pub api_status: Option<String>,
    pub api_status_code: u16,
}

impl Opts {
    pub fn new(content: Content) -> Self {
        Self {
            content,
            drop_after: None,
            token: None,
            max_clients: None,
            kick_old: false,
            stream_status: 200,
            api_status: None,
            api_status_code: 200,
        }
    }
}

#[derive(Default)]
pub struct Counters {
    pub connections: AtomicUsize,
    pub active: AtomicUsize,
    pub bytes_sent: AtomicU64,
    pub api_requests: AtomicUsize,
    pub auth_seen: Mutex<Vec<String>>,
}

pub struct FakeBoard {
    pub addr: SocketAddr,
    pub counters: Arc<Counters>,
    kick: watch::Sender<u64>,
    task: tokio::task::JoinHandle<()>,
}

impl FakeBoard {
    pub async fn start(opts: Opts) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let counters = Arc::new(Counters::default());
        let (kick, _) = watch::channel(0u64);
        let c = counters.clone();
        let k = kick.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    break;
                };
                let (opts, c, k) = (opts.clone(), c.clone(), k.clone());
                tokio::spawn(async move {
                    let _ = handle(sock, opts, c, k).await;
                });
            }
        });
        Self {
            addr,
            counters,
            kick,
            task,
        }
    }

    pub fn url(&self) -> String {
        format!("http://{}/stream.ts", self.addr)
    }

    pub fn status_url(&self) -> String {
        format!("http://{}/api/status", self.addr)
    }

    pub fn active(&self) -> usize {
        self.counters.active.load(Ordering::SeqCst)
    }

    pub fn connections(&self) -> usize {
        self.counters.connections.load(Ordering::SeqCst)
    }
}

impl Drop for FakeBoard {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct ActiveGuard(Arc<Counters>);
impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn handle(
    mut sock: TcpStream,
    opts: Opts,
    c: Arc<Counters>,
    kick: watch::Sender<u64>,
) -> std::io::Result<()> {
    let mut head = Vec::new();
    let mut buf = [0u8; 1024];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = sock.read(&mut buf).await?;
        if n == 0 {
            return Ok(());
        }
        head.extend_from_slice(&buf[..n]);
    }
    let text = String::from_utf8_lossy(&head).to_string();
    let path = text.split_whitespace().nth(1).unwrap_or("").to_owned();
    let auth = text
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("authorization")
                .then(|| v.trim().to_owned())
        })
        .unwrap_or_default();
    c.auth_seen
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(auth.clone());
    if let Some(t) = &opts.token {
        if auth != format!("Bearer {t}") {
            return reply(
                &mut sock,
                401,
                r#"{"error":"auth_required","auth_required":true}"#,
            )
            .await;
        }
    }
    if path == "/api/status" {
        c.api_requests.fetch_add(1, Ordering::SeqCst);
        return match &opts.api_status {
            Some(b) => reply(&mut sock, opts.api_status_code, b).await,
            None => reply(&mut sock, 404, "not found").await,
        };
    }
    if path != "/stream.ts" {
        return reply(&mut sock, 404, "not found").await;
    }
    if opts.stream_status != 200 {
        return reply(&mut sock, opts.stream_status, "no").await;
    }
    if let Some(max) = opts.max_clients {
        if c.active.load(Ordering::SeqCst) >= max {
            return reply(&mut sock, 503, "busy").await;
        }
    }
    c.connections.fetch_add(1, Ordering::SeqCst);
    c.active.fetch_add(1, Ordering::SeqCst);
    let _guard = ActiveGuard(c.clone());
    let mut kicked = kick.subscribe();
    if opts.kick_old {
        kick.send_modify(|v| *v += 1);
        kicked.borrow_and_update();
    }
    sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nConnection: close\r\n\r\n")
        .await?;

    let (bytes, chunk, interval, looping) = match opts.content {
        Content::Loop {
            bytes,
            chunk,
            interval,
        } => (bytes, chunk, interval, true),
        Content::Once {
            bytes,
            chunk,
            interval,
        } => (bytes, chunk, interval, false),
    };
    let mut sent = 0usize;
    let mut pos = 0usize;
    loop {
        if pos >= bytes.len() {
            if !looping {
                // silent but open, until the client goes away or we are kicked
                let mut b = [0u8; 64];
                tokio::select! {
                    _ = sock.read(&mut b) => {}
                    _ = kicked.changed() => {}
                }
                return Ok(());
            }
            pos = 0;
        }
        let mut end = (pos + chunk).min(bytes.len());
        if let Some(d) = opts.drop_after {
            if sent >= d {
                return Ok(()); // close
            }
            end = end.min(pos + (d - sent));
        }
        tokio::select! {
            r = sock.write_all(&bytes[pos..end]) => r?,
            _ = kicked.changed() => return Ok(()),
        }
        c.bytes_sent.fetch_add((end - pos) as u64, Ordering::SeqCst);
        sent += end - pos;
        pos = end;
        if !interval.is_zero() {
            tokio::select! {
                () = tokio::time::sleep(interval) => {}
                _ = kicked.changed() => return Ok(()),
            }
        }
    }
}

async fn reply(sock: &mut TcpStream, code: u16, body: &str) -> std::io::Result<()> {
    let reason = match code {
        200 => "OK",
        401 => "Unauthorized",
        404 => "Not Found",
        503 => "Service Unavailable",
        _ => "Status",
    };
    let msg = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    sock.write_all(msg.as_bytes()).await?;
    sock.shutdown().await
}
