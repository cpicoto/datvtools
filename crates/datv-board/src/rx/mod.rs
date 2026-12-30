// SPDX-License-Identifier: GPL-3.0-or-later
//! Board receive path: one `/stream.ts` reader (or UDP/RTP listener) per board, fed into
//! [`datv_ts::TsMonitor`], with the raw TS re-served over UDP.
//!
//! Port of the I/O half of `LibreSDR/TsStreamMonitor.cs` (`StartHttp`/`HttpReceiveLoop`,
//! `Start`/`ReceiveLoop`, `Forward`, `SetProgramForward`) and of the RX daemon status polling in
//! `LibreSDR/LibreSDRForm.cs` (`StatusTimer_Tick`, `PollDaemonAsync`).
//!
//! ```no_run
//! # async fn demo() -> Result<(), datv_board::rx::RxError> {
//! use datv_board::rx::{BoardRx, BoardRxConfig};
//! let mut cfg = BoardRxConfig::http("SDR101", "http://192.0.2.10:8088/stream.ts");
//! cfg.udp_outputs.push("127.0.0.1:5600".parse().unwrap());
//! let rx = BoardRx::start(cfg).await?;
//! let mut status = rx.status();
//! status.changed().await.ok();
//! println!("locked={} name={}", status.borrow().ts.locked, status.borrow().ts.service_name);
//! rx.shutdown().await;
//! # Ok(()) }
//! ```

mod board_status;
mod config;
mod framing;
mod probe;
mod programs;
pub mod status_api;

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket as StdUdpSocket};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use bytes::Bytes;
use datv_ts::{TsEvent, TsMonitor, TsStatus};
use serde::Serialize;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, MissedTickBehavior};

pub use board_status::{BoardRxStatus, NEEDS_PAIRING};
pub use config::{
    parse_forward_endpoint, parse_program_forward, BoardRxConfig, ConfigError, RxInput,
    DEFAULT_CONNECT_TIMEOUT, DEFAULT_READ_IDLE_TIMEOUT, RECONNECT_DELAY, REPEATER_NOT_FOUND_TEXT,
    STATUS_POLL_INTERVAL, STATUS_POLL_TIMEOUT,
};
pub use framing::{for_each_packet, StreamFramer, UNIT_SIZE};
pub use probe::{probe_two_clients, ClientReport, ProbeConfig, ProbeReport, ProbeVerdict};
pub use programs::{single_program_pat, ProgramForward, ProgramOutputStats, PROGRAM_FLUSH};

/// Raw-TS broadcast capacity for in-process subscribers ([`BoardRx::subscribe_ts`]).
const TS_CHANNEL_CAPACITY: usize = 1024;
const EVENT_CHANNEL_CAPACITY: usize = 256;
/// How long [`BoardRx::shutdown`] waits for its tasks before aborting them.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(3);

/// Errors starting a [`BoardRx`].
#[derive(Debug, thiserror::Error)]
pub enum RxError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("Could not open the transport stream input on UDP {addr}: {source}")]
    Bind {
        addr: SocketAddr,
        #[source]
        source: io::Error,
    },
    #[error("could not open a UDP output socket: {0}")]
    OutputSocket(#[source] io::Error),
    #[error("HTTP client: {0}")]
    Http(#[from] reqwest::Error),
}

/// One whole-stream UDP output.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OutputStats {
    pub addr: String,
    pub datagrams: u64,
    pub bytes: u64,
    /// Datagrams not sent because the socket buffer was full (never waits).
    pub dropped: u64,
    pub send_errors: u64,
}

/// What `GET /status` returns. The [`TsStatus`] fields are flattened to the top level.
#[derive(Debug, Clone, Serialize)]
pub struct RxStatus {
    pub board_id: String,
    /// `board_daemon`, `repeater_output` or `udp`.
    pub source: String,
    /// The `/stream.ts` URL or `udp://addr:port`.
    pub input: String,
    /// False once the reader stopped (shutdown).
    pub running: bool,
    /// HTTP: a 2xx `/stream.ts` response is being read. UDP: the socket is open.
    pub connected: bool,
    /// The C# `HttpStreamError` texts; empty while the stream flows.
    pub stream_error: String,
    /// Connection attempts after the first one.
    pub reconnects: u64,
    pub bytes_in: u64,
    #[serde(flatten)]
    pub ts: TsStatus,
    /// Same as `stats.bitrate_kbps` (convenience).
    pub bitrate_kbps: f64,
    /// Last good `GET /api/status` of the RX daemon (board-daemon source only).
    pub board: Option<BoardRxStatus>,
    /// The C# status-line text when the last poll failed; empty otherwise.
    pub board_error: String,
    pub outputs: Vec<OutputStats>,
    pub program_outputs: Vec<ProgramOutputStats>,
    /// Time of this snapshot, RFC 3339 in UTC (for example `2026-12-20T01:15:42.123Z`).
    pub updated: String,
}

#[derive(Debug)]
struct OutputSlot {
    addr: SocketAddr,
    stats: OutputStats,
    last_error: Option<io::ErrorKind>,
}

/// Everything the reader, the ticker and the poller share. Only ever locked for short,
/// non-blocking work: UDP sends use non-blocking sockets and drop when the buffer is full.
#[derive(Debug)]
struct Core {
    board_id: String,
    source: String,
    input: String,
    monitor: TsMonitor,
    framer: StreamFramer,
    router: programs::ProgramRouter,
    outputs: Vec<OutputSlot>,
    sock_v4: Option<StdUdpSocket>,
    sock_v6: Option<StdUdpSocket>,
    running: bool,
    connected: bool,
    stream_error: String,
    reconnects: u64,
    bytes_in: u64,
    board: Option<BoardRxStatus>,
    board_error: String,
    events_tx: broadcast::Sender<TsEvent>,
    ts_tx: broadcast::Sender<Bytes>,
}

fn output_socket(v6: bool) -> io::Result<StdUdpSocket> {
    let bind: SocketAddr = if v6 {
        (Ipv6Addr::UNSPECIFIED, 0).into()
    } else {
        (Ipv4Addr::UNSPECIFIED, 0).into()
    };
    let s = StdUdpSocket::bind(bind)?;
    s.set_nonblocking(true)?;
    Ok(s)
}

fn send_on(
    v4: &Option<StdUdpSocket>,
    v6: &Option<StdUdpSocket>,
    addr: SocketAddr,
    data: &[u8],
) -> io::Result<()> {
    let sock = if addr.is_ipv4() { v4 } else { v6 };
    let sock = sock
        .as_ref()
        .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "no socket for this family"))?;
    sock.send_to(data, addr).map(|_| ())
}

impl Core {
    fn new(
        cfg: &BoardRxConfig,
        events_tx: broadcast::Sender<TsEvent>,
        ts_tx: broadcast::Sender<Bytes>,
    ) -> Result<Self, RxError> {
        let mut need_v4 = cfg.udp_outputs.iter().any(SocketAddr::is_ipv4);
        let mut need_v6 = cfg.udp_outputs.iter().any(SocketAddr::is_ipv6);
        if let Some(pf) = cfg.program_forward {
            need_v4 |= pf.host.is_ipv4();
            need_v6 |= pf.host.is_ipv6();
        }
        let sock_v4 = need_v4
            .then(|| output_socket(false))
            .transpose()
            .map_err(RxError::OutputSocket)?;
        let sock_v6 = need_v6
            .then(|| output_socket(true))
            .transpose()
            .map_err(RxError::OutputSocket)?;
        Ok(Self {
            board_id: cfg.board_id.clone(),
            source: cfg.source.clone(),
            input: cfg.input.describe(),
            monitor: TsMonitor::with_lock_timeout(cfg.lock_timeout),
            framer: StreamFramer::new(),
            router: programs::ProgramRouter::new(cfg.program_forward, cfg.udp_outputs.clone()),
            outputs: cfg
                .udp_outputs
                .iter()
                .map(|&addr| OutputSlot {
                    addr,
                    stats: OutputStats {
                        addr: addr.to_string(),
                        datagrams: 0,
                        bytes: 0,
                        dropped: 0,
                        send_errors: 0,
                    },
                    last_error: None,
                })
                .collect(),
            sock_v4,
            sock_v6,
            running: true,
            connected: false,
            stream_error: String::new(),
            reconnects: 0,
            bytes_in: 0,
            board: None,
            board_error: String::new(),
            events_tx,
            ts_tx,
        })
    }

    /// HTTP bytes, any chunking. Returns true when something worth publishing happened.
    fn ingest_stream(&mut self, now: Duration, bytes: &[u8]) -> bool {
        self.bytes_in += bytes.len() as u64;
        let mut framer = std::mem::take(&mut self.framer);
        let mut notable = false;
        framer.push(bytes, &mut |unit| notable |= self.process_unit(now, unit));
        self.framer = framer;
        notable
    }

    /// One UDP datagram, forwarded as received (RTP header included, as the C# does).
    fn ingest_datagram(&mut self, now: Duration, datagram: &[u8]) -> bool {
        self.bytes_in += datagram.len() as u64;
        self.process_unit(now, datagram)
    }

    /// One datagram / 1316-byte unit: forward it, parse it, route its packets per program.
    fn process_unit(&mut self, now: Duration, unit: &[u8]) -> bool {
        self.forward_whole(unit);
        if self.ts_tx.receiver_count() > 0 {
            let _ = self.ts_tx.send(Bytes::copy_from_slice(unit));
        }
        let events = self.monitor.feed_datagram(now, unit);
        let notable = self.handle_events(events);
        if self.router.enabled() {
            let Self {
                router,
                monitor,
                sock_v4,
                sock_v6,
                ..
            } = self;
            let mut send = |addr: SocketAddr, d: &[u8]| send_on(sock_v4, sock_v6, addr, d);
            for_each_packet(unit, |p| router.route_packet(now, p, &mut send));
            // The monitor has the latest PAT, also one that spans packets: an older
            // single-packet PAT earlier in this datagram must not win.
            router.set_pat_ids(monitor.pat_ids());
            router.flush_aged(now, &mut send);
        }
        notable
    }

    /// C# `Forward` (`TsStreamMonitor.cs:324-329`), to every output, never waiting.
    fn forward_whole(&mut self, unit: &[u8]) {
        for slot in &mut self.outputs {
            match send_on(&self.sock_v4, &self.sock_v6, slot.addr, unit) {
                Ok(()) => {
                    slot.stats.datagrams += 1;
                    slot.stats.bytes += unit.len() as u64;
                    slot.last_error = None;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => slot.stats.dropped += 1,
                Err(e) => {
                    slot.stats.send_errors += 1;
                    if slot.last_error != Some(e.kind()) {
                        tracing::warn!("[LibreSDR] TS forward to {} failed: {e}", slot.addr);
                        slot.last_error = Some(e.kind());
                    }
                }
            }
        }
    }

    /// Broadcast the events; keep the per-program table in step. True for anything but `Stats`.
    fn handle_events(&mut self, events: Vec<TsEvent>) -> bool {
        let mut notable = false;
        for e in events {
            if !matches!(e, TsEvent::Stats(_)) {
                notable = true;
                log_event(&self.board_id, &e);
            }
            let _ = self.events_tx.send(e);
        }
        if notable && self.router.enabled() {
            let programs = self.monitor.status().programs;
            self.router.sync(&programs);
            self.router.set_pat_ids(self.monitor.pat_ids());
        }
        notable
    }

    /// The 500 ms timer: lock timeout, aged per-program datagrams.
    fn tick(&mut self, now: Duration) {
        let events = self.monitor.tick(now);
        self.handle_events(events);
        if self.router.enabled() {
            let Self {
                router,
                sock_v4,
                sock_v6,
                ..
            } = self;
            router.flush_aged(now, &mut |addr, d| send_on(sock_v4, sock_v6, addr, d));
        }
    }

    fn snapshot(&self) -> RxStatus {
        let ts = self.monitor.status();
        RxStatus {
            board_id: self.board_id.clone(),
            source: self.source.clone(),
            input: self.input.clone(),
            running: self.running,
            connected: self.connected,
            stream_error: self.stream_error.clone(),
            reconnects: self.reconnects,
            bytes_in: self.bytes_in,
            bitrate_kbps: ts.stats.bitrate_kbps,
            ts,
            board: self.board.clone(),
            board_error: self.board_error.clone(),
            outputs: self.outputs.iter().map(|o| o.stats.clone()).collect(),
            program_outputs: self.router.stats(),
            updated: rfc3339_utc(std::time::SystemTime::now()),
        }
    }
}

fn log_event(board: &str, e: &TsEvent) {
    match e {
        TsEvent::Locked { generation } => {
            tracing::info!("[LibreSDR] {board}: TS locked (generation {generation})")
        }
        TsEvent::Unlocked { generation } => {
            tracing::info!("[LibreSDR] {board}: TS unlocked (generation {generation})")
        }
        TsEvent::ServiceChanged {
            service_id,
            name,
            provider,
        } => tracing::info!(
            "[LibreSDR] {board}: service {service_id} name '{name}' provider '{provider}'"
        ),
        other => tracing::debug!("[LibreSDR] {board}: {other:?}"),
    }
}

struct Shared {
    core: Mutex<Core>,
    status_tx: watch::Sender<RxStatus>,
    origin: Instant,
}

impl Shared {
    fn now(&self) -> Duration {
        self.origin.elapsed()
    }

    fn lock(&self) -> MutexGuard<'_, Core> {
        self.core.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Run `f` on the core and, if it returns true, publish a fresh status snapshot.
    fn update(&self, f: impl FnOnce(&mut Core) -> bool) {
        let mut core = self.lock();
        if f(&mut core) {
            self.status_tx.send_replace(core.snapshot());
        }
    }
}

/// One board's receiver: exactly one stream reader (HTTP or UDP), a 500 ms ticker and, for the
/// board-daemon source, the RX daemon status poller. Dropping it aborts the tasks; prefer
/// [`shutdown`](Self::shutdown).
pub struct BoardRx {
    shared: Arc<Shared>,
    status_rx: watch::Receiver<RxStatus>,
    shutdown_tx: watch::Sender<bool>,
    tasks: JoinSet<()>,
}

impl std::fmt::Debug for BoardRx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BoardRx")
            .field("board_id", &self.status_rx.borrow().board_id)
            .finish_non_exhaustive()
    }
}

impl BoardRx {
    /// Opens the sockets (a UDP bind error is returned here) and starts the tasks.
    pub async fn start(cfg: BoardRxConfig) -> Result<Self, RxError> {
        cfg.validate()?;
        let (events_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let (ts_tx, _) = broadcast::channel(TS_CHANNEL_CAPACITY);
        let core = Core::new(&cfg, events_tx, ts_tx)?;
        let (status_tx, status_rx) = watch::channel(core.snapshot());
        let shared = Arc::new(Shared {
            core: Mutex::new(core),
            status_tx,
            origin: Instant::now(),
        });
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let mut tasks = JoinSet::new();

        let mut forwards = String::new();
        if !cfg.udp_outputs.is_empty() {
            let list: Vec<String> = cfg.udp_outputs.iter().map(|a| a.to_string()).collect();
            forwards.push_str(&format!(", forwarding to {}", list.join(", ")));
        }
        if let Some(pf) = cfg.program_forward {
            forwards.push_str(&format!(", programs to {}:{}+n", pf.host, pf.base_port));
        }

        match &cfg.input {
            RxInput::Http {
                url,
                not_found_message,
            } => {
                let client = reqwest::Client::builder()
                    .no_proxy()
                    .connect_timeout(cfg.connect_timeout)
                    .tcp_nodelay(true)
                    .build()?;
                tracing::info!(
                    "[LibreSDR] {}: TS monitor reading {url}{forwards}",
                    cfg.board_id
                );
                tasks.spawn(http_reader(
                    shared.clone(),
                    client,
                    HttpReaderCfg {
                        url: url.clone(),
                        not_found_message: not_found_message.clone(),
                        token: cfg.token.clone(),
                        reconnect_delay: cfg.reconnect_delay,
                        header_timeout: cfg.connect_timeout,
                        idle_timeout: cfg.read_idle_timeout,
                    },
                    shutdown_rx.clone(),
                ));
            }
            RxInput::Udp { listen, port } => {
                let sock = bind_udp_input(*listen, *port)?;
                tracing::info!(
                    "[LibreSDR] {}: TS monitor listening on {}:{port}{forwards}",
                    cfg.board_id,
                    listen
                );
                shared.update(|c| {
                    c.connected = true;
                    true
                });
                tasks.spawn(udp_reader(shared.clone(), sock, shutdown_rx.clone()));
            }
            RxInput::Local { description } => {
                tracing::info!(
                    "[LibreSDR] {}: TS monitor fed by {description}{forwards}",
                    cfg.board_id
                );
            }
        }

        tasks.spawn(ticker(
            shared.clone(),
            cfg.tick_interval,
            shutdown_rx.clone(),
        ));

        if let Some(url) = cfg.status_poll_url.clone() {
            let client = reqwest::Client::builder()
                .no_proxy()
                .timeout(cfg.status_poll_timeout)
                .build()?;
            tasks.spawn(status_poller(
                shared.clone(),
                client,
                url,
                cfg.token.clone(),
                cfg.status_poll_interval,
                shutdown_rx.clone(),
            ));
        }

        Ok(Self {
            shared,
            status_rx,
            shutdown_tx,
            tasks,
        })
    }

    /// Latest status; changes at every tick (500 ms), on lock/PSI events and on link changes.
    pub fn status(&self) -> watch::Receiver<RxStatus> {
        self.status_rx.clone()
    }

    /// Every [`TsEvent`] the monitor produces. A receiver that falls behind gets `Lagged`; the
    /// reader never waits for it.
    pub fn subscribe_events(&self) -> broadcast::Receiver<TsEvent> {
        self.shared.lock().events_tx.subscribe()
    }

    /// The raw TS, in the same units as the UDP outputs. A receiver that falls behind loses data
    /// (`Lagged`); the reader never waits for it.
    pub fn subscribe_ts(&self) -> broadcast::Receiver<Bytes> {
        self.shared.lock().ts_tx.subscribe()
    }

    /// The handle an in-process receiver ([`RxInput::Local`]) pushes its TS and radio status
    /// through. It can be cloned and used from any thread; it never blocks on the async tasks.
    /// For HTTP and UDP inputs it works too, but mixes with the reader's data.
    pub fn local_feed(&self) -> LocalFeed {
        LocalFeed {
            shared: self.shared.clone(),
        }
    }

    /// Stop the reader (closing the board connection / UDP socket), the ticker and the poller.
    pub async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send(true);
        let deadline = tokio::time::sleep(SHUTDOWN_GRACE);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                next = self.tasks.join_next() => {
                    if next.is_none() { break; }
                }
                () = &mut deadline => {
                    tracing::warn!("[LibreSDR] receiver tasks did not stop in time - aborting");
                    self.tasks.shutdown().await;
                    break;
                }
            }
        }
        self.shared.update(|c| {
            c.running = false;
            c.connected = false;
            // send what is still buffered, so the final counters match what went out
            let Core {
                router,
                sock_v4,
                sock_v6,
                ..
            } = c;
            router.flush_all(&mut |addr, d| send_on(sock_v4, sock_v6, addr, d));
            true
        });
    }
}

/// Input side of an in-process receiver: see [`BoardRx::local_feed`].
#[derive(Clone)]
pub struct LocalFeed {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for LocalFeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalFeed").finish_non_exhaustive()
    }
}

impl LocalFeed {
    /// Transport-stream bytes, any chunking (framed into 1316-byte units like an HTTP stream).
    pub fn push_ts(&self, bytes: &[u8]) {
        let now = self.shared.now();
        self.shared
            .update(|c| c.running && c.ingest_stream(now, bytes));
    }

    /// The receiver is running (`error` empty) or has stopped / failed (`error` says why; shown
    /// like the HTTP stream errors).
    pub fn set_link(&self, connected: bool, error: &str) {
        self.shared.update(|c| {
            if !c.running {
                return false; // the receiver was shut down: the feed has no effect
            }
            let changed = c.connected != connected || c.stream_error != error;
            if !connected {
                c.framer.clear();
            }
            c.connected = connected;
            if c.stream_error != error {
                c.stream_error = error.to_owned();
            }
            changed
        });
    }

    /// Radio status, reported the way the board daemon's `/api/status` is (`None` with an error
    /// text when unavailable). Published with the next tick.
    pub fn set_board(&self, board: Option<BoardRxStatus>, error: &str) {
        self.shared.update(|c| {
            c.board = board;
            if c.board_error != error {
                c.board_error = error.to_owned();
            }
            false
        });
    }
}

/// Resolves when shutdown is requested (or the [`BoardRx`] is gone).
async fn wait_shutdown(rx: &mut watch::Receiver<bool>) {
    loop {
        if *rx.borrow_and_update() {
            return;
        }
        if rx.changed().await.is_err() {
            return;
        }
    }
}

struct HttpReaderCfg {
    url: String,
    not_found_message: Option<String>,
    token: Option<String>,
    reconnect_delay: Duration,
    header_timeout: Duration,
    idle_timeout: Option<Duration>,
}

/// C# `HttpReceiveLoop` (`TsStreamMonitor.cs:260-322`): GET with the Bearer token, read until the
/// board closes, wait 2 s, again. The monitor is not reset on reconnect (only `StartHttp` resets
/// it), so a quick reconnect keeps the lock session.
async fn http_reader(
    shared: Arc<Shared>,
    client: reqwest::Client,
    cfg: HttpReaderCfg,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut first = true;
    let mut last_error = String::new();
    loop {
        if !first {
            shared.update(|c| {
                c.reconnects += 1;
                false
            });
        }
        first = false;
        let error = tokio::select! {
            biased;
            () = wait_shutdown(&mut shutdown) => break,
            e = http_once(&shared, &client, &cfg) => e,
        };
        shared.update(|c| {
            c.connected = false;
            c.framer.clear();
            c.stream_error = error.clone();
            true
        });
        if error != last_error {
            tracing::warn!("[LibreSDR] {}", error);
            last_error = error;
        } else {
            tracing::debug!("[LibreSDR] {}", error);
        }
        tokio::select! {
            biased;
            () = wait_shutdown(&mut shutdown) => break,
            () = tokio::time::sleep(cfg.reconnect_delay) => {}
        }
    }
    shared.update(|c| {
        c.running = false;
        c.connected = false;
        true
    });
}

/// One connection. Returns the C# `HttpStreamError` text for why it ended.
async fn http_once(shared: &Shared, client: &reqwest::Client, cfg: &HttpReaderCfg) -> String {
    let mut req = client.get(&cfg.url);
    if let Some(t) = cfg.token.as_deref().filter(|t| !t.is_empty()) {
        req = req.bearer_auth(t);
    }
    let resp = match tokio::time::timeout(cfg.header_timeout, req.send()).await {
        Err(_) => return "stream.ts: no response from the board".into(),
        Ok(Err(e)) => return format!("stream.ts: {}", error_chain(&e)),
        Ok(Ok(r)) => r,
    };
    let code = resp.status();
    if !code.is_success() {
        return if code == reqwest::StatusCode::UNAUTHORIZED {
            "stream.ts: the board needs pairing".into()
        } else if code == reqwest::StatusCode::NOT_FOUND && cfg.not_found_message.is_some() {
            cfg.not_found_message.clone().unwrap_or_default()
        } else {
            format!("stream.ts: HTTP {}", code.as_u16())
        };
    }
    tracing::info!("[LibreSDR] connected to {}", cfg.url);
    shared.update(|c| {
        c.connected = true;
        c.stream_error.clear();
        true
    });
    let mut resp = resp;
    loop {
        let next = match cfg.idle_timeout {
            Some(t) => match tokio::time::timeout(t, resp.chunk()).await {
                Ok(r) => r,
                Err(_) => {
                    return format!(
                        "stream.ts: no data for {} s - reconnecting",
                        t.as_secs_f32()
                    )
                }
            },
            None => resp.chunk().await,
        };
        match next {
            Ok(Some(bytes)) => {
                let now = shared.now();
                shared.update(|c| c.ingest_stream(now, &bytes));
            }
            Ok(None) => return "stream.ts closed by the board - reconnecting".into(),
            Err(e) => return format!("stream.ts: {}", error_chain(&e)),
        }
    }
}

fn error_chain(e: &dyn std::error::Error) -> String {
    let mut s = e.to_string();
    let mut src = e.source();
    while let Some(inner) = src {
        let t = inner.to_string();
        if !s.contains(&t) {
            s.push_str(": ");
            s.push_str(&t);
        }
        src = inner.source();
    }
    s
}

/// C# `Start` (`TsStreamMonitor.cs:209-237`): SO_REUSEADDR, 4 MB receive buffer, bind the address
/// (or any address and join the group for 224-239.x.x.x).
fn bind_udp_input(listen: IpAddr, port: u16) -> Result<tokio::net::UdpSocket, RxError> {
    use socket2::{Domain, Protocol, Socket, Type};
    let multicast = matches!(listen, IpAddr::V4(a) if a.is_multicast());
    let bind_ip = if multicast {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
    } else {
        listen
    };
    let addr = SocketAddr::new(bind_ip, port);
    let err = |source| RxError::Bind { addr, source };
    let sock =
        Socket::new(Domain::for_address(addr), Type::DGRAM, Some(Protocol::UDP)).map_err(err)?;
    sock.set_reuse_address(true).map_err(err)?;
    let _ = sock.set_recv_buffer_size(4 * 1024 * 1024);
    sock.bind(&addr.into()).map_err(err)?;
    if let IpAddr::V4(group) = listen {
        if multicast {
            sock.join_multicast_v4(&group, &Ipv4Addr::UNSPECIFIED)
                .map_err(err)?;
        }
    }
    sock.set_nonblocking(true).map_err(err)?;
    tokio::net::UdpSocket::from_std(sock.into()).map_err(err)
}

/// C# `ReceiveLoop` (`TsStreamMonitor.cs:424-457`): forward each datagram as received, then parse
/// it. Socket errors (ICMP port unreachable on Windows) are logged and listening goes on.
async fn udp_reader(
    shared: Arc<Shared>,
    sock: tokio::net::UdpSocket,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut buf = vec![0u8; 65536];
    loop {
        let r = tokio::select! {
            biased;
            () = wait_shutdown(&mut shutdown) => break,
            r = sock.recv_from(&mut buf) => r,
        };
        match r {
            Ok((n, _from)) => {
                let now = shared.now();
                shared.update(|c| c.ingest_datagram(now, &buf[..n]));
            }
            Err(e) => {
                tracing::debug!("[LibreSDR] TS socket error: {e}");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }
    drop(sock);
    shared.update(|c| {
        c.running = false;
        c.connected = false;
        true
    });
}

/// The C# 500 ms status timer: lock timeout, then publish.
async fn ticker(shared: Arc<Shared>, every: Duration, mut shutdown: watch::Receiver<bool>) {
    let mut iv = tokio::time::interval(every);
    iv.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            () = wait_shutdown(&mut shutdown) => break,
            _ = iv.tick() => {}
        }
        let now = shared.now();
        shared.update(|c| {
            c.tick(now);
            true
        });
    }
}

/// C# `PollDaemonAsync` every `RssiIntervalMs` (board-daemon source only). Runs in its own task,
/// so a slow board API never delays the stream reader.
async fn status_poller(
    shared: Arc<Shared>,
    client: reqwest::Client,
    url: String,
    token: Option<String>,
    every: Duration,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut iv = tokio::time::interval(every);
    iv.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            () = wait_shutdown(&mut shutdown) => break,
            _ = iv.tick() => {}
        }
        let r = tokio::select! {
            biased;
            () = wait_shutdown(&mut shutdown) => break,
            r = board_status::poll(&client, &url, token.as_deref()) => r,
        };
        shared.update(|c| {
            match r {
                Ok(s) => {
                    c.board = Some(s);
                    c.board_error.clear();
                }
                Err(e) => {
                    if c.board_error != e {
                        tracing::warn!("[LibreSDR] {}: {e}", c.board_id);
                    }
                    c.board = None;
                    c.board_error = e;
                }
            }
            true
        });
    }
}

/// `t` as RFC 3339 in UTC with milliseconds, without a date library.
fn rfc3339_utc(t: std::time::SystemTime) -> String {
    let d = t.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let secs = d.as_secs();
    let (days, rem) = ((secs / 86_400) as i64, secs % 86_400);
    // civil date from days since 1970-01-01 (Howard Hinnant's algorithm)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        rem / 60 % 60,
        rem % 60,
        d.subsec_millis()
    )
}

#[cfg(test)]
mod tests;
