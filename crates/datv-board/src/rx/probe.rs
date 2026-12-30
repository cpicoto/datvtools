// SPDX-License-Identifier: GPL-3.0-or-later
//! Does the board serve two `/stream.ts` clients at once? (Plan open question 4.)
//!
//! Client A connects and reads alone for `warmup`; then client B connects and both read for
//! `overlap`. The report says whether B got data, and whether A kept getting data after B came.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use tokio::time::Instant;

/// Probe timing. Its `Debug` output hides the token.
#[derive(Clone)]
pub struct ProbeConfig {
    pub url: String,
    pub token: Option<String>,
    /// A alone.
    pub warmup: Duration,
    /// A and B together.
    pub overlap: Duration,
    pub connect_timeout: Duration,
}

impl std::fmt::Debug for ProbeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProbeConfig")
            .field("url", &self.url)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("warmup", &self.warmup)
            .field("overlap", &self.overlap)
            .field("connect_timeout", &self.connect_timeout)
            .finish()
    }
}

impl ProbeConfig {
    pub fn new(url: &str) -> Self {
        Self {
            url: url.to_owned(),
            token: None,
            warmup: Duration::from_secs(3),
            overlap: Duration::from_secs(10),
            connect_timeout: Duration::from_secs(5),
        }
    }
}

/// One client's view.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ClientReport {
    /// HTTP status, `None` if no response arrived.
    pub http_status: Option<u16>,
    /// Connect / read error, if any.
    pub error: String,
    /// Bytes read while A was alone (always 0 for B).
    pub bytes_alone: u64,
    /// Bytes read while both were connected.
    pub bytes_overlap: u64,
    /// Of those, bytes read in the second half of the overlap (data buffered in the network when
    /// the board stops feeding a client shows up in the first half only).
    pub bytes_overlap_late: u64,
    /// The board closed this client's stream before the probe ended.
    pub closed_by_board: bool,
    /// The first bytes looked like MPEG-TS (0x47 every 188 bytes).
    pub looks_like_ts: bool,
}

/// Outcome.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProbeVerdict {
    /// Both clients received data at the same time.
    BothReceive,
    /// The first client got nothing on its own (no signal? not paired? wrong URL?).
    NoDataOnFirst,
    /// The board answered B with an error or refused the connection.
    SecondRefused,
    /// B connected but got no data (or was closed) while A kept streaming.
    SecondStarved,
    /// When B connected, A was closed or stopped receiving (the board serves one client: the newest).
    FirstDropped,
    /// A closed on its own before B connected: nothing can be said about two clients.
    FirstClosedAlone,
}

/// Probe result.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ProbeReport {
    pub url: String,
    pub verdict: ProbeVerdict,
    pub first: ClientReport,
    pub second: ClientReport,
    pub warmup_ms: u64,
    pub overlap_ms: u64,
}

impl ProbeReport {
    /// One line for a person.
    pub fn summary(&self) -> String {
        let rate = |b: u64, ms: u64| {
            if ms == 0 {
                0.0
            } else {
                b as f64 * 8.0 / ms as f64
            }
        };
        let a_alone = rate(self.first.bytes_alone, self.warmup_ms);
        let a_both = rate(self.first.bytes_overlap, self.overlap_ms);
        let b_both = rate(self.second.bytes_overlap, self.overlap_ms);
        let what = match self.verdict {
            ProbeVerdict::BothReceive => "the board serves two /stream.ts clients at once",
            ProbeVerdict::NoDataOnFirst => {
                "inconclusive: the first client received nothing on its own"
            }
            ProbeVerdict::SecondRefused => "the board refused the second client",
            ProbeVerdict::SecondStarved => "the second client connected but received no data",
            ProbeVerdict::FirstClosedAlone => {
                "inconclusive: the first client was closed before the second connected"
            }
            ProbeVerdict::FirstDropped => {
                "the board dropped (or stopped feeding) the first client when the second connected"
            }
        };
        format!(
            "{what} - A alone {a_alone:.0} kbit/s, A with B {a_both:.0} kbit/s, B {b_both:.0} kbit/s"
        )
    }
}

#[derive(Default)]
struct Counters {
    alone: AtomicU64,
    overlap: AtomicU64,
    late: AtomicU64,
    closed: AtomicBool,
    ts_ok: AtomicBool,
    status: AtomicU64, // 0 = none
    error: std::sync::Mutex<String>,
}

fn looks_like_ts(b: &[u8]) -> bool {
    let Some(start) = b.iter().position(|&x| x == 0x47) else {
        return false;
    };
    let tail = &b[start..];
    tail.len() >= 3 * 188 && (0..3).all(|k| tail[k * 188] == 0x47)
}

async fn client(http: reqwest::Client, cfg: ProbeConfig, phase: Arc<AtomicU8>, c: Arc<Counters>) {
    let mut req = http.get(&cfg.url);
    if let Some(t) = cfg.token.as_deref().filter(|t| !t.is_empty()) {
        req = req.bearer_auth(t);
    }
    let resp = match tokio::time::timeout(cfg.connect_timeout, req.send()).await {
        Err(_) => {
            *c.error.lock().unwrap_or_else(|e| e.into_inner()) = "no response".into();
            return;
        }
        Ok(Err(e)) => {
            *c.error.lock().unwrap_or_else(|e| e.into_inner()) = e.to_string();
            return;
        }
        Ok(Ok(r)) => r,
    };
    c.status
        .store(u64::from(resp.status().as_u16()), Ordering::SeqCst);
    if !resp.status().is_success() {
        return;
    }
    let mut resp = resp;
    let mut head = Vec::new();
    loop {
        match resp.chunk().await {
            Ok(Some(b)) => {
                if head.len() < 4096 {
                    head.extend_from_slice(&b);
                    if looks_like_ts(&head) {
                        c.ts_ok.store(true, Ordering::SeqCst);
                    }
                }
                let n = b.len() as u64;
                match phase.load(Ordering::SeqCst) {
                    0 => c.alone.fetch_add(n, Ordering::SeqCst),
                    1 => c.overlap.fetch_add(n, Ordering::SeqCst),
                    _ => {
                        c.late.fetch_add(n, Ordering::SeqCst);
                        c.overlap.fetch_add(n, Ordering::SeqCst)
                    }
                };
            }
            Ok(None) => {
                c.closed.store(true, Ordering::SeqCst);
                return;
            }
            Err(e) => {
                *c.error.lock().unwrap_or_else(|e| e.into_inner()) = e.to_string();
                c.closed.store(true, Ordering::SeqCst);
                return;
            }
        }
    }
}

fn report(c: &Counters) -> ClientReport {
    let status = c.status.load(Ordering::SeqCst);
    ClientReport {
        http_status: (status != 0).then_some(status as u16),
        error: c.error.lock().unwrap_or_else(|e| e.into_inner()).clone(),
        bytes_alone: c.alone.load(Ordering::SeqCst),
        bytes_overlap: c.overlap.load(Ordering::SeqCst),
        bytes_overlap_late: c.late.load(Ordering::SeqCst),
        closed_by_board: c.closed.load(Ordering::SeqCst),
        looks_like_ts: c.ts_ok.load(Ordering::SeqCst),
    }
}

/// Run the probe. Never touches the board's configuration; it only reads `/stream.ts` twice.
pub async fn probe_two_clients(cfg: ProbeConfig) -> Result<ProbeReport, reqwest::Error> {
    let http = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(cfg.connect_timeout)
        .build()?;
    let phase = Arc::new(AtomicU8::new(0));
    let a = Arc::new(Counters::default());
    let b = Arc::new(Counters::default());

    // Owned by a JoinSet: if the probe future is dropped, both clients are aborted with it
    // and do not keep a board's streaming slot.
    let mut clients = tokio::task::JoinSet::new();
    let t0 = Instant::now();
    clients.spawn(client(http.clone(), cfg.clone(), phase.clone(), a.clone()));
    tokio::time::sleep(cfg.warmup).await;
    let warmup_ms = t0.elapsed().as_millis() as u64;
    let first_closed_alone = a.closed.load(Ordering::SeqCst);
    phase.store(1, Ordering::SeqCst);
    let t1 = Instant::now();
    clients.spawn(client(http, cfg.clone(), phase.clone(), b.clone()));
    tokio::time::sleep(cfg.overlap / 2).await;
    phase.store(2, Ordering::SeqCst);
    tokio::time::sleep(cfg.overlap - cfg.overlap / 2).await;
    let overlap_ms = t1.elapsed().as_millis() as u64;
    clients.shutdown().await;

    let first = report(&a);
    let second = report(&b);
    let verdict = if first.bytes_alone == 0 {
        ProbeVerdict::NoDataOnFirst
    } else if first_closed_alone {
        ProbeVerdict::FirstClosedAlone
    } else if second.http_status.is_none_or(|s| !(200..300).contains(&s)) {
        ProbeVerdict::SecondRefused
    } else {
        let a_ok = !first.closed_by_board && first.bytes_overlap_late > 0;
        let b_ok = !second.closed_by_board && second.bytes_overlap_late > 0;
        match (a_ok, b_ok) {
            (true, true) => ProbeVerdict::BothReceive,
            (true, false) => ProbeVerdict::SecondStarved,
            (false, _) => ProbeVerdict::FirstDropped,
        }
    };
    Ok(ProbeReport {
        url: cfg.url,
        verdict,
        first,
        second,
        warmup_ms,
        overlap_ms,
    })
}
