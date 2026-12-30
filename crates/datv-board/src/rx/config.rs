// SPDX-License-Identifier: GPL-3.0-or-later
//! What a [`BoardRx`](super::BoardRx) reads and where it sends it.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use super::programs::ProgramForward;

/// C# reconnect delay after any `/stream.ts` failure or close (`TsStreamMonitor.cs:319`).
pub const RECONNECT_DELAY: Duration = Duration::from_secs(2);
/// C# RX daemon status poll cadence (`LibreSDRForm.RssiIntervalMs`, `LibreSDRForm.cs:51`).
pub const STATUS_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// C# `SdrBoardHttp` request timeout (`SdrBoard.cs:182`).
pub const STATUS_POLL_TIMEOUT: Duration = Duration::from_secs(5);
/// Not in the C# (its `/stream.ts` client waits forever): a board that keeps the TCP connection
/// open but stops sending is reconnected after this long without a byte.
pub const DEFAULT_READ_IDLE_TIMEOUT: Duration = Duration::from_secs(10);
/// TCP connect / response-header timeout for `/stream.ts`.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// C# `RepeaterNotFoundText` (`LibreSDRForm.cs:56`).
pub const REPEATER_NOT_FOUND_TEXT: &str =
    "this firmware has no repeater output stream (needs a newer DVB-T firmware)";

/// Where the transport stream comes from (the C# `SdrRxSource` input modes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RxInput {
    /// HTTP `GET .../stream.ts` (board-daemon :8088, or the repeater output on the TX daemon :8089).
    Http {
        url: String,
        /// Status text for HTTP 404 (repeater output on an old firmware); `None` for the generic one.
        not_found_message: Option<String>,
    },
    /// Raw TS or RTP/TS datagrams on a local UDP port (the IIOD source; a 224-239.x.x.x address joins
    /// that multicast group).
    Udp { listen: IpAddr, port: u16 },
    /// A receiver running inside this process (the HackRF DVB-T demodulator): TS bytes and radio
    /// status arrive through the [`LocalFeed`](super::LocalFeed) from
    /// [`BoardRx::local_feed`](super::BoardRx::local_feed). `description` is shown as the input.
    Local { description: String },
}

impl RxInput {
    pub fn describe(&self) -> String {
        match self {
            RxInput::Http { url, .. } => url.clone(),
            RxInput::Udp { listen, port } => format!("udp://{}", SocketAddr::new(*listen, *port)),
            RxInput::Local { description } => description.clone(),
        }
    }
}

/// Configuration of one board's receiver actor. Its `Debug` output hides the token.
#[derive(Clone)]
pub struct BoardRxConfig {
    /// `SDR101` etc. (only used in logs and the status JSON).
    pub board_id: String,
    /// `board_daemon`, `repeater_output` or `udp` (status JSON only).
    pub source: String,
    pub input: RxInput,
    /// Pairing token, sent as `Authorization: Bearer` on `/stream.ts` and `/api/status`.
    pub token: Option<String>,
    /// Whole-stream UDP outputs (OBS, the ffmpeg audio path, ...). Every one gets every datagram.
    pub udp_outputs: Vec<SocketAddr>,
    /// Single-program outputs (off when `None`).
    pub program_forward: Option<ProgramForward>,
    /// `GET /api/status` of the RX daemon, polled every [`status_poll_interval`](Self::status_poll_interval).
    pub status_poll_url: Option<String>,
    pub lock_timeout: Duration,
    /// How often the lock timeout is evaluated and the status published (C# 500 ms UI timer).
    pub tick_interval: Duration,
    pub reconnect_delay: Duration,
    pub connect_timeout: Duration,
    pub read_idle_timeout: Option<Duration>,
    pub status_poll_interval: Duration,
    pub status_poll_timeout: Duration,
}

/// Bad settings.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("Invalid TS forward endpoint '{0}' (expected ip:port)")]
    ForwardEndpoint(String),
    #[error("Invalid program forward address '{0}' (expected an IP address)")]
    ProgramForwardHost(String),
    #[error("Invalid program forward base port {0}")]
    ProgramForwardPort(i32),
    #[error("Invalid TS listen address '{0}'")]
    ListenAddress(String),
    #[error("Invalid TS UDP port {0}")]
    ListenPort(i32),
    #[error("Invalid board port {0}")]
    BoardPort(i32),
    #[error("UDP output {0} feeds the UDP input: it would loop")]
    FeedbackLoop(SocketAddr),
    #[error("{0} must be more than zero")]
    ZeroInterval(&'static str),
}

impl std::fmt::Debug for BoardRxConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BoardRxConfig")
            .field("board_id", &self.board_id)
            .field("source", &self.source)
            .field("input", &self.input)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("udp_outputs", &self.udp_outputs)
            .field("program_forward", &self.program_forward)
            .field("status_poll_url", &self.status_poll_url)
            .field("lock_timeout", &self.lock_timeout)
            .field("tick_interval", &self.tick_interval)
            .field("reconnect_delay", &self.reconnect_delay)
            .field("connect_timeout", &self.connect_timeout)
            .field("read_idle_timeout", &self.read_idle_timeout)
            .field("status_poll_interval", &self.status_poll_interval)
            .field("status_poll_timeout", &self.status_poll_timeout)
            .finish()
    }
}

impl BoardRxConfig {
    /// Settings the tasks cannot run with: a zero tick, or a zero poll interval while polling.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.tick_interval.is_zero() {
            return Err(ConfigError::ZeroInterval("tick_interval"));
        }
        if self.status_poll_url.is_some() && self.status_poll_interval.is_zero() {
            return Err(ConfigError::ZeroInterval("status_poll_interval"));
        }
        if let RxInput::Udp { listen, port } = self.input {
            // an output that comes straight back in would forward every datagram forever
            let local = |ip: IpAddr| {
                ip == listen
                    || (ip.is_loopback() && (listen.is_loopback() || listen.is_unspecified()))
            };
            if let Some(out) = self
                .udp_outputs
                .iter()
                .find(|o| o.port() == port && local(o.ip()))
            {
                return Err(ConfigError::FeedbackLoop(*out));
            }
        }
        Ok(())
    }

    fn base(board_id: &str, source: &str, input: RxInput) -> Self {
        Self {
            board_id: board_id.to_owned(),
            source: source.to_owned(),
            input,
            token: None,
            udp_outputs: Vec::new(),
            program_forward: None,
            status_poll_url: None,
            lock_timeout: datv_ts::DEFAULT_LOCK_TIMEOUT,
            tick_interval: datv_ts::STATUS_INTERVAL,
            reconnect_delay: RECONNECT_DELAY,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            read_idle_timeout: Some(DEFAULT_READ_IDLE_TIMEOUT),
            status_poll_interval: STATUS_POLL_INTERVAL,
            status_poll_timeout: STATUS_POLL_TIMEOUT,
        }
    }

    /// Read an HTTP `/stream.ts`, C# defaults otherwise.
    pub fn http(board_id: &str, url: &str) -> Self {
        Self::base(
            board_id,
            "board_daemon",
            RxInput::Http {
                url: url.to_owned(),
                not_found_message: None,
            },
        )
    }

    /// Listen for UDP datagrams, C# defaults otherwise.
    pub fn udp(board_id: &str, listen: IpAddr, port: u16) -> Self {
        Self::base(board_id, "udp", RxInput::Udp { listen, port })
    }

    /// An in-process receiver (`source` is e.g. `hackrf`), C# defaults otherwise. Feed it through
    /// [`BoardRx::local_feed`](super::BoardRx::local_feed).
    pub fn local(board_id: &str, source: &str, description: &str) -> Self {
        Self::base(
            board_id,
            source,
            RxInput::Local {
                description: description.to_owned(),
            },
        )
    }
}

/// C# `ParseEndpoint` (`TsStreamMonitor.cs:1192-1203`): blank = none; otherwise `ip:port`
/// with a port above 0.
pub fn parse_forward_endpoint(text: &str) -> Result<Option<SocketAddr>, ConfigError> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(None);
    }
    match t.parse::<SocketAddr>() {
        Ok(ep) if ep.port() > 0 => Ok(Some(ep)),
        _ => Err(ConfigError::ForwardEndpoint(text.to_owned())),
    }
}

/// C# `SetProgramForward` (`TsStreamMonitor.cs:174-190`): blank host = 127.0.0.1, base port 0 = off.
pub fn parse_program_forward(
    host: &str,
    base_port: i32,
) -> Result<Option<ProgramForward>, ConfigError> {
    let addr = if host.trim().is_empty() {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    } else {
        host.trim()
            .parse()
            .map_err(|_| ConfigError::ProgramForwardHost(host.to_owned()))?
    };
    if !(0..=65535).contains(&base_port) {
        return Err(ConfigError::ProgramForwardPort(base_port));
    }
    Ok((base_port > 0).then_some(ProgramForward {
        host: addr,
        base_port: base_port as u16,
    }))
}
