// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! A fake receiver for testing what drives the receivers (the GUI's supervisor, scripts):
//! it takes the flags of `datv-hackrf-rx`, describes itself with `--describe`, and prints
//! generated status lines in the same JSON shape, spectrum included. It touches no hardware
//! and is never shipped in a release.
//!
//! ```text
//! datv-fake-rx --json                      # searching, then locked after 2 s
//! datv-fake-rx --json --udp 127.0.0.1:5600 # also sends null TS packets while locked
//! datv-fake-rx --json --fail-after 3       # the "radio" is lost after 3 s: exit code 1
//! datv-fake-rx --json --never-lock         # stays searching
//! datv-fake-rx --json --ignore-stop        # has to be killed
//! ```

use std::io::Write;
use std::net::{SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::{CommandFactory, Parser, ValueEnum};
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum Standard {
    Auto,
    T,
    T2,
}

#[derive(Parser, Debug)]
#[command(
    name = "datv-fake-rx",
    version,
    about = "Fake DATV receiver for tests (no radio)"
)]
struct Args {
    /// Channel centre in MHz.
    #[arg(long, default_value_t = 435.25)]
    freq: f64,
    /// Channel bandwidth in MHz.
    #[arg(long, default_value_t = 2.0)]
    bw: f64,
    /// Standard: auto (search for both), t (DVB-T) or t2 (DVB-T2).
    #[arg(long, value_enum, default_value_t = Standard::Auto)]
    standard: Standard,
    /// LNA gain 0..40 dB (8 dB steps).
    #[arg(long, default_value_t = 32)]
    lna: u32,
    /// VGA gain 0..62 dB (2 dB steps).
    #[arg(long, default_value_t = 24)]
    vga: u32,
    /// Turn on the 14 dB RF amplifier.
    #[arg(long)]
    amp: bool,
    /// Antenna power (bias tee). Accepted and ignored: there is no antenna.
    #[arg(long)]
    bias_tee: bool,
    /// Tune the radio this many kHz above the channel (moves the spectrum's centre).
    #[arg(long, default_value_t = 1750.0)]
    offset_khz: f64,
    /// Radio clock error in ppm. Accepted and ignored.
    #[arg(long, default_value_t = 0.0)]
    ppm: f64,
    /// HackRF serial number (or its end). Accepted and ignored.
    #[arg(long, default_value = "")]
    serial: String,
    /// Write the null TS packets to this file while locked.
    #[arg(long)]
    ts_out: Option<PathBuf>,
    /// Send null TS packets as UDP datagrams (7 packets each) to this address while locked.
    #[arg(long)]
    udp: Option<SocketAddr>,
    /// Stop after this many seconds (0 = run until stopped).
    #[arg(long, default_value_t = 0.0, value_parser = seconds)]
    seconds: f64,
    /// Print the status as JSON lines (with a generated spectrum: 1024 bins in dBFS).
    #[arg(long)]
    json: bool,
    /// Status interval in milliseconds.
    #[arg(long, default_value_t = 1000)]
    status_ms: u64,
    /// Stop when standard input closes.
    #[arg(long)]
    stdin_watch: bool,
    /// Print a JSON description of this program and its parameters, and exit.
    #[arg(long)]
    describe: bool,
    /// List two made-up radios and exit.
    #[arg(long)]
    list: bool,
    /// Seconds of searching before the fake lock.
    #[arg(long, default_value_t = 2.0, value_parser = seconds)]
    lock_after: f64,
    /// Never lock.
    #[arg(long)]
    never_lock: bool,
    /// Lose the fake radio after this many seconds and exit with code 1 (0 = never).
    #[arg(long, default_value_t = 0.0, value_parser = seconds)]
    fail_after: f64,
    /// Hang when asked to stop, as a receiver whose radio driver is stuck.
    #[arg(long)]
    ignore_stop: bool,
}

/// A duration in seconds: finite and not negative.
fn seconds(s: &str) -> Result<f64, String> {
    match s.parse::<f64>() {
        Ok(v) if v.is_finite() && v >= 0.0 => Ok(v),
        Ok(_) => Err("must be a finite number of seconds, 0 or more".into()),
        Err(e) => Err(e.to_string()),
    }
}

/// The standard that locks, as `datv-hackrf-rx` decides it: 1.7 MHz is DVB-T2 only.
fn locked_standard(a: &Args) -> Result<Standard, String> {
    if (a.bw - 1.7).abs() < 1e-9 {
        return match a.standard {
            Standard::T => Err("DVB-T has no 1.7 MHz channel".into()),
            _ => Ok(Standard::T2),
        };
    }
    Ok(a.standard)
}

/// Transport stream rate while locked, Mbit/s (2K QPSK 1/2 GI 1/4 in 2 MHz).
const TS_MBPS: f64 = 1.756;
const BINS: usize = 1024;

fn description() -> anyhow::Result<Value> {
    use datv_rx_cli::describe::{describe, About, Extra};
    let e = |flag, unit, min, max, step| Extra {
        flag,
        unit: Some(unit),
        min,
        max,
        step,
        live: false,
    };
    let extras = [
        e("offset-khz", "kHz", None, None, None),
        e("ppm", "ppm", None, None, None),
        e("freq", "MHz", Some(1.0), Some(6000.0), None),
        e("bw", "MHz", Some(1.0), Some(8.0), None),
        e("lna", "dB", Some(0.0), Some(40.0), Some(8.0)),
        e("vga", "dB", Some(0.0), Some(62.0), Some(2.0)),
        e("seconds", "s", Some(0.0), None, None),
        e("status-ms", "ms", Some(100.0), Some(60_000.0), None),
        e("lock-after", "s", Some(0.0), None, None),
        e("fail-after", "s", Some(0.0), None, None),
    ];
    let about = About {
        hardware: "none (fake receiver for tests)",
        status_version: 1,
        outputs: &["udp", "ts-out"],
        spectrum: true,
        constellation: false,
    };
    Ok(describe(&Args::command(), &about, &extras)?)
}

/// A small deterministic noise source.
struct Lcg(u32);

impl Lcg {
    fn next(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 8) as f32 / (1u32 << 24) as f32
    }
}

/// A spectrum like the HackRF's: noise around -60 dBFS, the channel raised when on air.
fn spectrum(a: &Args, on_air: bool, rng: &mut Lcg) -> Value {
    let offset_mhz = a.offset_khz / 1000.0;
    let span = a.bw * 8.0 / 7.0 * 4.0;
    let center = a.freq + offset_mhz;
    let bins: Vec<f32> = (0..BINS)
        .map(|i| {
            let f = center - span / 2.0 + span * (i as f64 + 0.5) / BINS as f64;
            let mut db = -60.0 + 2.0 * (rng.next() - 0.5);
            if i == BINS / 2 {
                db += 20.0; // the DC spike
            }
            if on_air && (f - a.freq).abs() < a.bw * 0.95 / 2.0 {
                db += 25.0;
            }
            (db * 10.0).round() / 10.0
        })
        .collect();
    json!({
        "center_mhz": center,
        "span_mhz": span,
        "channel_mhz": a.freq,
        "channel_bw_mhz": a.bw,
        "bins_db": bins,
    })
}

fn status(a: &Args, locked: bool, error: &str, ok: u64, rng: &mut Lcg) -> Value {
    let std = locked_standard(a).unwrap_or(a.standard);
    let standard = match (locked, std) {
        (false, _) => "searching",
        (true, Standard::T2) => "DVB-T2",
        (true, _) => "DVB-T",
    };
    let tps = match (locked, std) {
        (false, _) => "",
        (true, Standard::T2) => "DVB-T2 2K QPSK 1/2",
        (true, _) => "2K QPSK 1/2 GI 1/4",
    };
    let wobble = f64::from(rng.next()) - 0.5;
    json!({
        "source": "fake",
        "running": error.is_empty(),
        "error": error,
        "frequency_mhz": a.freq,
        "bandwidth_mhz": a.bw,
        "radio_rate": a.bw * 8e6 * 4.0 / 7.0,
        "filter_hz": 6_000_000,
        "lna_db": a.lna,
        "vga_db": a.vga,
        "amp": a.amp,
        "input_dbfs": -30.0 + wobble,
        "clip_fraction": 0.0,
        "dropped_transfers": 0,
        "transfer_errors": 0,
        "standard": standard,
        "ts_locked": locked,
        "tps": tps,
        "snr_db": if locked { 18.0 + wobble } else { 0.0 },
        "cfo_hz": if locked { 300.0 + 10.0 * wobble } else { 0.0 },
        "clock_ppm": if locked { 0.4 } else { 0.0 },
        "ts_mbps": if locked { TS_MBPS } else { 0.0 },
        "ok_packets": ok,
        "bad_packets": 0,
        "reacquisitions": 0,
        "spectrum": if a.json { spectrum(a, locked, rng) } else { Value::Null },
    })
}

fn main() -> anyhow::Result<()> {
    let a = Args::parse();
    if a.describe {
        println!("{}", serde_json::to_string_pretty(&description()?)?);
        return Ok(());
    }
    if a.list {
        for (serial, bus) in [("fake0001", "1"), ("fake0002", "2")] {
            if a.json {
                println!(
                    "{}",
                    json!({"serial": serial, "name": "Fake radio", "bus": bus})
                );
            } else {
                println!("{serial} (Fake radio, {bus})");
            }
        }
        return Ok(());
    }
    locked_standard(&a).map_err(anyhow::Error::msg)?;
    let mut ts_out = a
        .ts_out
        .as_ref()
        .map(std::fs::File::create)
        .transpose()?
        .map(std::io::BufWriter::new);
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    ctrlc::set_handler(move || s2.store(true, Ordering::Relaxed))?;
    if a.stdin_watch {
        let gone = stop.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 256];
            let mut stdin = std::io::stdin().lock();
            while matches!(std::io::Read::read(&mut stdin, &mut buf), Ok(n) if n > 0) {}
            gone.store(true, Ordering::Relaxed);
        });
    }
    let udp = match a.udp {
        Some(addr) => {
            let s = UdpSocket::bind(if addr.is_ipv4() {
                "0.0.0.0:0"
            } else {
                "[::]:0"
            })?;
            s.connect(addr)?;
            Some(s)
        }
        None => None,
    };
    // null packets: PID 0x1FFF
    let mut datagram = Vec::with_capacity(7 * 188);
    for _ in 0..7 {
        datagram.extend_from_slice(&[0x47, 0x1f, 0xff, 0x10]);
        datagram.extend(std::iter::repeat_n(0xffu8, 184));
    }
    let t0 = Instant::now();
    let every = Duration::from_millis(a.status_ms.clamp(100, 60_000));
    let mut next_status = every;
    let mut rng = Lcg(1);
    let mut sent_packets = 0u64;
    let mut out = std::io::stdout().lock();
    let tick = Duration::from_millis(20);
    loop {
        std::thread::sleep(tick);
        let el = t0.elapsed();
        let secs = el.as_secs_f64();
        let locked = !a.never_lock && secs >= a.lock_after;
        if locked {
            // keep the packet count (and the UDP output) at the TS rate
            let due = ((secs - a.lock_after) * TS_MBPS * 1e6 / (188.0 * 8.0)) as u64;
            while sent_packets + 7 <= due {
                if let Some(u) = &udp {
                    let _ = u.send(&datagram);
                }
                if let Some(f) = &mut ts_out {
                    f.write_all(&datagram)?;
                }
                sent_packets += 7;
            }
        }
        let failed = a.fail_after > 0.0 && secs >= a.fail_after;
        let asked = stop.load(Ordering::Relaxed) && !a.ignore_stop;
        let done = asked || failed || (a.seconds > 0.0 && secs >= a.seconds);
        if el >= next_status || done {
            next_status += every;
            let error = if failed {
                "the fake radio was lost"
            } else {
                ""
            };
            let s = status(&a, locked, error, sent_packets, &mut rng);
            let line = if a.json {
                s.to_string()
            } else {
                format!(
                    "{secs:6.1}s  {}  SNR {:5.1} dB  TS {:.3} Mbit/s  ok {}{}",
                    if locked {
                        format!("LOCK {}", s["tps"].as_str().unwrap_or_default())
                    } else {
                        "searching".into()
                    },
                    s["snr_db"].as_f64().unwrap_or_default(),
                    s["ts_mbps"].as_f64().unwrap_or_default(),
                    sent_packets,
                    if failed {
                        "  ! the fake radio was lost"
                    } else {
                        ""
                    },
                )
            };
            if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
                break; // stdout closed: the parent is gone
            }
        }
        if failed {
            anyhow::bail!("the fake radio was lost");
        }
        if done {
            break;
        }
    }
    if let Some(mut f) = ts_out {
        f.flush()?;
    }
    Ok(())
}
