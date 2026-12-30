// SPDX-License-Identifier: GPL-3.0-or-later
//! `datv-sdr-rx`: one LibreSDR/PlutoSky board's transport stream, received and re-served.
//!
//! Reads the board's `/stream.ts` (or UDP/RTP), works out lock and callsign with `datv-ts`,
//! re-sends the TS to UDP outputs and serves `GET /status` / `GET /health` on 127.0.0.1:18092.
//! See the README for the status endpoint.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::Parser;
use datv_board::rx::{
    parse_forward_endpoint, parse_program_forward, probe_two_clients, status_api, BoardRx,
    BoardRxConfig, ProbeConfig, ProbeVerdict, RxInput,
};
use tokio::sync::mpsc;

/// Default status endpoint.
const DEFAULT_STATUS_LISTEN: &str = "127.0.0.1:18092";

#[derive(Debug, Parser)]
#[command(
    name = "datv-sdr-rx",
    version,
    about = "SDR board TS ingest sidecar: /stream.ts -> lock/callsign status + UDP re-serve"
)]
struct Args {
    /// Virtual device id (config.csv "COM Port" column), e.g. SDR101.
    #[arg(long, default_value = "SDR101")]
    board_id: String,

    /// Read this HTTP stream, e.g. http://192.0.2.10:8088/stream.ts.
    #[arg(long, conflicts_with = "udp_listen")]
    url: Option<String>,

    /// Listen for raw TS / RTP datagrams on this address, e.g. 0.0.0.0:1234.
    #[arg(long)]
    udp_listen: Option<SocketAddr>,

    /// Whole-stream UDP output (repeatable), e.g. 127.0.0.1:5600.
    #[arg(long = "udp-out", value_name = "IP:PORT")]
    udp_out: Vec<String>,

    /// Single-program outputs: program n of the PAT to IP:(BASEPORT+n).
    #[arg(long, value_name = "IP:BASEPORT")]
    program_forward: Option<String>,

    /// RX daemon status URL: "auto" (board-daemon :8088 only), "off", or a URL.
    #[arg(long, default_value = "auto")]
    status_poll: String,

    /// Environment variable holding the pairing token (never pass it on the command line).
    #[arg(long, default_value = "DATV_SDR_TOKEN")]
    token_env: String,

    /// File holding the pairing token (first line).
    #[arg(long)]
    token_file: Option<PathBuf>,

    /// Lock timeout in ms (default 1500).
    #[arg(long)]
    lock_timeout_ms: Option<u64>,

    /// Delay before reconnecting /stream.ts, in ms (C#: 2000).
    #[arg(long, default_value_t = 2000)]
    reconnect_ms: u64,

    /// Reconnect when /stream.ts sends nothing for this long, in ms; 0 = never (C# behaviour).
    #[arg(long, default_value_t = 10_000)]
    idle_timeout_ms: u64,

    /// Status endpoint address. Port 0 picks a free port (printed on stdout).
    #[arg(long, default_value = DEFAULT_STATUS_LISTEN)]
    status_listen: SocketAddr,

    /// Allow a non-loopback status address (status only: shutdown stays loopback-only).
    #[arg(long)]
    allow_remote_status: bool,

    /// Exit when stdin reaches EOF (the parent process went away).
    #[arg(long)]
    exit_on_stdin_eof: bool,

    /// Log filter (tracing EnvFilter syntax; RUST_LOG wins).
    #[arg(long, default_value = "info")]
    log_filter: String,

    /// Open two /stream.ts readers and report whether the board feeds both, then exit.
    #[arg(long)]
    probe_two_clients: bool,

    /// Probe: seconds the first client reads alone.
    #[arg(long, default_value_t = 3.0, value_parser = probe_seconds)]
    probe_warmup_s: f64,

    /// Probe: seconds both clients read together.
    #[arg(long, default_value_t = 10.0, value_parser = probe_seconds)]
    probe_overlap_s: f64,
}

/// Log messages go to standard error.
fn init_logging(args: &Args) -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .or_else(|_| tracing_subscriber::EnvFilter::try_new(&args.log_filter))?;
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init()
        .map_err(|e| anyhow::anyhow!("{e}"))
}

fn read_token(args: &Args) -> Result<Option<String>> {
    if let Some(path) = &args.token_file {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading token file {}", path.display()))?;
        let t = text.lines().next().unwrap_or("").trim().to_owned();
        return Ok((!t.is_empty()).then_some(t));
    }
    Ok(std::env::var(&args.token_env)
        .ok()
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty()))
}

fn build_config(args: &Args) -> Result<BoardRxConfig> {
    let mut cfg = if let Some(url) = &args.url {
        let mut c = BoardRxConfig::http(&args.board_id, url);
        if args.status_poll == "auto" {
            if let Ok(u) = reqwest::Url::parse(url) {
                if u.port_or_known_default() == Some(8088) && u.path().ends_with("/stream.ts") {
                    let mut s = u.clone();
                    s.set_path(&u.path().replace("/stream.ts", "/api/status"));
                    c.status_poll_url = Some(s.to_string());
                }
            }
        }
        c
    } else if let Some(addr) = args.udp_listen {
        BoardRxConfig::udp(&args.board_id, addr.ip(), addr.port())
    } else {
        bail!("give --url or --udp-listen");
    };

    match args.status_poll.as_str() {
        "auto" => {}
        "off" => cfg.status_poll_url = None,
        url => cfg.status_poll_url = Some(url.to_owned()),
    }
    if !matches!(cfg.input, RxInput::Http { .. }) && args.status_poll == "auto" {
        cfg.status_poll_url = None;
    }
    for o in &args.udp_out {
        if let Some(ep) = parse_forward_endpoint(o)? {
            if !cfg.udp_outputs.contains(&ep) {
                cfg.udp_outputs.push(ep);
            }
        }
    }
    if let Some(pf) = &args.program_forward {
        let (host, port) = pf
            .rsplit_once(':')
            .with_context(|| format!("--program-forward {pf}: expected IP:BASEPORT"))?;
        let port: i32 = port
            .parse()
            .with_context(|| format!("--program-forward {pf}: bad port"))?;
        cfg.program_forward = parse_program_forward(host.trim_matches(['[', ']']), port)?;
    }
    if let Some(ms) = args.lock_timeout_ms {
        cfg.lock_timeout = Duration::from_millis(ms);
    }
    cfg.reconnect_delay = Duration::from_millis(args.reconnect_ms);
    cfg.read_idle_timeout =
        (args.idle_timeout_ms > 0).then(|| Duration::from_millis(args.idle_timeout_ms));
    cfg.token = read_token(args)?;
    Ok(cfg)
}

/// Probe durations: finite, 0 to one hour.
fn probe_seconds(s: &str) -> Result<f64, String> {
    match s.parse::<f64>() {
        Ok(v) if v.is_finite() && (0.0..=3600.0).contains(&v) => Ok(v),
        Ok(_) => Err("must be a number of seconds from 0 to 3600".into()),
        Err(e) => Err(e.to_string()),
    }
}

async fn run_probe(args: &Args) -> Result<ExitCode> {
    let Some(url) = args.url.clone() else {
        bail!("--probe-two-clients needs --url");
    };
    let mut pc = ProbeConfig::new(&url);
    pc.token = read_token(args)?;
    pc.warmup = Duration::from_secs_f64(args.probe_warmup_s.max(0.1));
    pc.overlap = Duration::from_secs_f64(args.probe_overlap_s.max(0.2));
    tracing::info!(
        "probing {url}: one client for {:?}, then two for {:?}",
        pc.warmup,
        pc.overlap
    );
    let report = probe_two_clients(pc).await?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    println!("{}", report.summary());
    Ok(if report.verdict == ProbeVerdict::BothReceive {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(2)
    })
}

async fn run(args: Args) -> Result<ExitCode> {
    if args.probe_two_clients {
        return run_probe(&args).await;
    }
    if !args.allow_remote_status && !is_loopback(args.status_listen.ip()) {
        bail!(
            "--status-listen {} is not a loopback address (add --allow-remote-status)",
            args.status_listen
        );
    }
    let cfg = build_config(&args)?;
    let listener = tokio::net::TcpListener::bind(args.status_listen)
        .await
        .with_context(|| format!("binding the status endpoint {}", args.status_listen))?;
    let local = listener.local_addr()?;

    let rx = BoardRx::start(cfg).await?;
    let (stop_tx, mut stop_rx) = mpsc::channel::<()>(4);
    // Shutdown over HTTP has no authentication, so it is offered on loopback only.
    let remote_stop = is_loopback(local.ip()).then(|| stop_tx.clone());
    let app = status_api::router(rx.status(), remote_stop);
    let (server_stop_tx, server_stop_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = server_stop_rx.await;
            })
            .await
    });

    // One machine-readable line for the parent process.
    println!(
        "{}",
        serde_json::json!({
            "event": "listening",
            "status_url": format!("http://{local}/status"),
            "health_url": format!("http://{local}/health"),
            "board_id": args.board_id,
        })
    );
    tracing::info!("[datv-sdr-rx] status on http://{local}/status");

    if args.exit_on_stdin_eof {
        // A detached thread, not a tokio task: the runtime would wait for a blocking
        // stdin read at shutdown, and the parent may keep stdin open.
        let tx = stop_tx.clone();
        std::thread::spawn(move || {
            let mut stdin = std::io::stdin().lock();
            let mut buf = [0u8; 256];
            while matches!(std::io::Read::read(&mut stdin, &mut buf), Ok(n) if n > 0) {}
            let _ = tx.blocking_send(());
        });
    }

    tokio::select! {
        _ = tokio::signal::ctrl_c() => tracing::info!("[datv-sdr-rx] Ctrl+C"),
        _ = stop_rx.recv() => tracing::info!("[datv-sdr-rx] shutdown requested"),
    }
    rx.shutdown().await;
    let _ = server_stop_tx.send(());
    match tokio::time::timeout(Duration::from_secs(3), server).await {
        Ok(Ok(Err(e))) => tracing::warn!("[datv-sdr-rx] status server: {e}"),
        Err(_) => tracing::warn!("[datv-sdr-rx] status server did not stop in time"),
        _ => {}
    }
    println!("{}", serde_json::json!({ "event": "stopped" }));
    Ok(ExitCode::SUCCESS)
}

fn is_loopback(ip: IpAddr) -> bool {
    ip.is_loopback()
}

fn main() -> ExitCode {
    let args = Args::parse();
    match init_logging(&args) {
        Ok(()) => {}
        Err(e) => {
            eprintln!("datv-sdr-rx: logging: {e:#}");
            return ExitCode::FAILURE;
        }
    };
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("datv-sdr-rx: runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    match rt.block_on(run(args)) {
        Ok(code) => code,
        Err(e) => {
            tracing::error!("[datv-sdr-rx] {e:#}");
            eprintln!("datv-sdr-rx: {e:#}");
            ExitCode::FAILURE
        }
    }
}
