// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto (datvrepeater). Based on OnAir by Kristijonas Adomaitis - https://on-air.dev

//! Bench tool: receive DVB-T or DVB-T2 with a HackRF (or from an IQ recording) and write the
//! transport stream to a file and/or UDP, printing the receiver status every second.
//!
//! ```text
//! datv-hackrf-rx --freq 435.25 --bw 2 --udp 127.0.0.1:5600
//! datv-hackrf-rx --record capture.cs8 --seconds 20       # a capture to send for analysis
//! datv-hackrf-rx --iq-file capture.cs8 --ts-out out.ts   # decode a capture
//! datv-hackrf-rx --bw 1.7 --standard t2                  # DVB-T2 in a 1.7 MHz channel
//! datv-hackrf-rx --bw 0.333                              # a 333 kHz narrow channel
//! datv-hackrf-rx --freq 1265 --auto                      # find the bandwidth and standard
//! datv-hackrf-rx --freq 1255 --standard fm               # analogue FM-ATV (Icom IC-905)
//! datv-hackrf-rx --freq 439.25 --standard am             # analogue AM-ATV, on its picture carrier
//! datv-hackrf-rx --freq 437.75 --auto --json --view-from 435.5 --view-to 440   # only this in the spectrum
//! ```

use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use clap::error::ErrorKind;
use clap::parser::ValueSource;
use clap::{CommandFactory, FromArgMatches, Parser};
use datv_hackrf::atv::{Sound, AM_WIDTH_MHZ, DEFAULT_WIDTH_MHZ, VIDEO_KBPS};
use datv_hackrf::auto::AM_OFFSET_KHZ;
use datv_hackrf::program::{stop_on_ctrl_c, stop_with_stdin, ts_sink, udp_output, voice_to_mp2};
use datv_hackrf::{would_overwrite, HackRfDvbt, HackRfSettings, IqFormat, Source, Wanted};

const NOTICE: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    "\nGPL-3.0-or-later. DVB-T receiver and HackRF driver ported from OnAir",
    "\nBased on OnAir by Kristijonas Adomaitis - https://on-air.dev",
    "\nOnAir contributors: https://github.com/adswill/OnAir-SDR/blob/main/CONTRIBUTORS.md",
    "\nDVB-T2 receiver ported from the WW7ATS DVB-T2 firmware (tezuka_fw, cpicoto) and OnAir's T2 library",
    "\nCodec 2 decoder ported from Codec 2 by David Rowe and contributors (LGPL-2.1) - https://github.com/drowe67/codec2"
);

#[derive(Parser, Debug)]
#[command(name = "datv-hackrf-rx", version = NOTICE, about = "HackRF DVB-T / DVB-T2 / FM-ATV / AM-ATV receiver (datvtools)", long_about = None,
          after_help = "Based on OnAir by Kristijonas Adomaitis - https://on-air.dev\nOnAir contributors: https://github.com/adswill/OnAir-SDR/blob/main/CONTRIBUTORS.md")]
struct Args {
    /// Channel centre in MHz.
    #[arg(long, default_value_t = 435.25)]
    freq: f64,
    /// Channel bandwidth in MHz, 1 to 8 (1.7 is DVB-T2 only), or a narrow channel:
    /// 0.005, 0.0125, 0.025, 0.03125, 0.05, 0.0625, 0.125, 0.25, 0.333, 0.5 or 0.667. With --standard fm: the width of the channel
    /// filter, 4 to 18, and 17 when not given.
    #[arg(long, default_value_t = 2.0)]
    bw: f64,
    /// Standard: auto (search for DVB-T and DVB-T2; with --auto also for the analogue ones), t
    /// (DVB-T), t2 (DVB-T2), fm (analogue FM-ATV, as the Icom IC-905 sends it) or am (analogue
    /// AM-ATV; --freq is the picture carrier). The analogue ones are made into MPEG-2 video and
    /// MP2 audio here.
    #[arg(long, value_enum, default_value_t = Wanted::Auto)]
    standard: Wanted,
    /// Sound of an analogue signal: auto, off, or how far it is above the picture in MHz.
    #[arg(long, default_value_t = Sound::Auto)]
    atv_sound: Sound,
    /// Video bit rate of the transport stream made from an analogue signal, in kbit/s.
    #[arg(long, default_value_t = datv_hackrf::atv::DEFAULT_VIDEO_KBPS,
          value_parser = clap::value_parser!(u32).range(i64::from(*VIDEO_KBPS.start())..=i64::from(*VIDEO_KBPS.end())))]
    atv_kbps: u32,
    /// Find the bandwidth and standard of the signal on --freq, decode it, and look again when
    /// it goes away. Signals on other frequencies are not decoded. --bw then only says how an
    /// --iq-file was recorded.
    #[arg(long, conflicts_with = "record")]
    auto: bool,
    /// LNA gain 0..40 dB (8 dB steps).
    #[arg(long, default_value_t = 32)]
    lna: u32,
    /// VGA gain 0..62 dB (2 dB steps).
    #[arg(long, default_value_t = 24)]
    vga: u32,
    /// Turn on the 14 dB RF amplifier.
    #[arg(long)]
    amp: bool,
    /// Antenna power (bias tee).
    #[arg(long)]
    bias_tee: bool,
    /// Tune the radio this many kHz above the channel (keeps the DC spike out of it). When not
    /// given: 0 with --standard fm, as the channel is as wide as the radio, and -1750 with am.
    #[arg(long, default_value_t = 1750.0, allow_negative_numbers = true)]
    offset_khz: f64,
    /// Radio clock error in ppm.
    #[arg(long, default_value_t = 0.0)]
    ppm: f64,
    /// HackRF serial number (or its end).
    #[arg(long, default_value = "")]
    serial: String,
    /// Decode an IQ recording instead of a radio (made at the same rate and offset, e.g. by --record).
    #[arg(long)]
    iq_file: Option<PathBuf>,
    /// Format of --iq-file.
    #[arg(long, value_enum, default_value_t = IqFormat::Cs8)]
    iq_format: IqFormat,
    /// Play --iq-file at the radio's pace instead of as fast as possible.
    #[arg(long)]
    realtime: bool,
    /// Also write the raw radio samples (signed 8-bit I/Q) here.
    #[arg(long)]
    record: Option<PathBuf>,
    /// Write the transport stream to this file.
    #[arg(long)]
    ts_out: Option<PathBuf>,
    /// Send the transport stream as UDP datagrams (7 packets each) to this address.
    #[arg(long)]
    udp: Option<SocketAddr>,
    /// Decode Codec 2 voice in the transport stream and send it as MP2 sound in its place, for
    /// players, as none knows Codec 2. Without this the stream stays as received.
    #[arg(long)]
    codec2: bool,
    /// Stop after this many seconds (0 = run until Ctrl+C).
    #[arg(long, default_value_t = 0.0)]
    seconds: f64,
    /// List the connected HackRFs and exit.
    #[arg(long)]
    list: bool,
    /// Print the status as JSON lines (with the input spectrum, in dBFS per bin).
    #[arg(long)]
    json: bool,
    /// Lowest frequency (MHz) in the spectrum of the status. With --view-to; --freq must be between
    /// them. With --auto the radio also takes in less while it looks for a signal: enough for this
    /// range and for the widest channel that fits in it around --freq (at least 2 MHz). Wider
    /// signals may then not be found.
    #[arg(long, requires = "view_to")]
    view_from: Option<f64>,
    /// Highest frequency (MHz) in the spectrum of the status. With --view-from.
    #[arg(long, requires = "view_from")]
    view_to: Option<f64>,
    /// Status interval in milliseconds.
    #[arg(long, default_value_t = 1000)]
    status_ms: u64,
    /// Stop when standard input closes (for a parent program: the receiver and the radio
    /// stop with it, even when the parent is killed).
    #[arg(long)]
    stdin_watch: bool,
    /// Print a JSON description of this program and its parameters, and exit.
    #[arg(long)]
    describe: bool,
}

/// The command line, with the defaults that depend on `--standard` filled in. Ends the program
/// for flags that do not go together.
fn arguments() -> Args {
    let mut cmd = Args::command();
    let matches = cmd.get_matches_mut();
    let mut a = Args::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());
    let given = |id: &str| {
        matches
            .value_source(id)
            .is_some_and(|s| s != ValueSource::DefaultValue)
    };
    if a.standard.atv(a.auto, a.atv_sound, a.atv_kbps).is_none()
        && (given("atv_sound") || given("atv_kbps"))
    {
        cmd.error(
            ErrorKind::ArgumentConflict,
            "--atv-sound and --atv-kbps need --standard fm, --standard am or --auto",
        )
        .exit();
    }
    let (bw, offset_khz) = match a.standard {
        Wanted::Fm => (DEFAULT_WIDTH_MHZ, 0.0),
        Wanted::Am => (AM_WIDTH_MHZ, AM_OFFSET_KHZ),
        _ => return a,
    };
    if a.standard == Wanted::Am && given("bw") {
        cmd.error(
            ErrorKind::ArgumentConflict,
            "--bw is not used with --standard am",
        )
        .exit();
    }
    if !given("bw") {
        a.bw = bw;
    }
    if !given("offset_khz") {
        a.offset_khz = offset_khz;
    }
    a
}

/// What `--describe` adds to the flag definitions: units and ranges.
fn description() -> Result<serde_json::Value, datv_rx_cli::describe::UnknownFlag> {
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
        e("freq", "MHz", Some(1.0), Some(6000.0), None),
        e("bw", "MHz", Some(0.005), Some(18.0), None),
        e("lna", "dB", Some(0.0), Some(40.0), Some(8.0)),
        e("vga", "dB", Some(0.0), Some(62.0), Some(2.0)),
        e(
            "atv-kbps",
            "kbit/s",
            Some(f64::from(*VIDEO_KBPS.start())),
            Some(f64::from(*VIDEO_KBPS.end())),
            None,
        ),
        e("offset-khz", "kHz", None, None, None),
        e("ppm", "ppm", None, None, None),
        e("seconds", "s", Some(0.0), None, None),
        e("view-from", "MHz", Some(1.0), Some(6000.0), None),
        e("view-to", "MHz", Some(1.0), Some(6000.0), None),
        e("status-ms", "ms", Some(100.0), Some(60_000.0), None),
    ];
    let about = About {
        hardware: "HackRF One",
        status_version: 1,
        outputs: &["udp", "ts-out"],
        spectrum: true,
        constellation: false,
    };
    describe(&Args::command(), &about, &extras)
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let a = arguments();
    if a.describe {
        println!("{}", serde_json::to_string_pretty(&description()?)?);
        return Ok(());
    }
    if a.list {
        for d in datv_hackrf::list()? {
            if a.json {
                let (serial, bus, pid) = (d.serial, d.bus, d.product_id);
                let radio = serde_json::json!({"serial": serial, "name": "HackRF", "bus": bus, "product_id": pid});
                println!("{radio}");
            } else {
                println!("{} (pid {:04x}, {})", d.serial, d.product_id, d.bus);
            }
        }
        return Ok(());
    }
    if let Some(input) = &a.iq_file {
        // before an output of the same name is created in its place
        if let Err(e) = std::fs::metadata(input) {
            anyhow::bail!("cannot read {}: {e}", input.display());
        }
        for (flag, out) in [("--ts-out", &a.ts_out), ("--record", &a.record)] {
            if out.as_ref().is_some_and(|o| would_overwrite(input, o)) {
                anyhow::bail!("{flag} is the same file as --iq-file: it would destroy the input");
            }
        }
    }
    // two writers would overwrite each other's bytes
    let check_outputs = || match (&a.ts_out, &a.record) {
        (Some(ts), Some(rec)) if would_overwrite(ts, rec) => {
            anyhow::bail!("--ts-out and --record are the same file")
        }
        _ => Ok(()),
    };
    check_outputs()?;
    let settings = HackRfSettings {
        frequency_mhz: a.freq,
        bandwidth_mhz: a.bw,
        lna_db: a.lna,
        vga_db: a.vga,
        amp: a.amp,
        bias_tee: a.bias_tee,
        tuning_offset_khz: a.offset_khz,
        ppm: a.ppm,
        serial: a.serial.clone(),
        standard: a.standard.digital(),
        atv: a.standard.atv(a.auto, a.atv_sound, a.atv_kbps),
        view_mhz: a.view_from.zip(a.view_to),
        ..HackRfSettings::default()
    };
    let source = match &a.iq_file {
        Some(p) => Source::File {
            path: p.clone(),
            format: a.iq_format,
            realtime: a.realtime,
            repeat: false,
        },
        None => Source::HackRf,
    };
    let file = a
        .ts_out
        .as_ref()
        .map(std::fs::File::create)
        .transpose()?
        .map(std::io::BufWriter::new);
    check_outputs()?; // again: two names of a new file only meet once it exists
    let udp = a.udp.map(udp_output).transpose()?;
    let ts_failed = Arc::new(OnceLock::new());
    let mut sink = ts_sink(file, udp, ts_failed.clone());
    if a.codec2 {
        sink = voice_to_mp2(sink);
    }
    // set by Ctrl+C or when the parent program is gone; before the radio (and its antenna
    // power) is turned on, so that no Ctrl+C can miss the clean stop
    let stop = Arc::new(AtomicBool::new(false));
    stop_on_ctrl_c(stop.clone())?;
    let rx = if a.auto {
        HackRfDvbt::start_auto(settings, source, sink)?
    } else {
        HackRfDvbt::start(settings, source, a.record.clone(), sink)?
    };
    if a.stdin_watch {
        stop_with_stdin(stop.clone());
    }
    let t0 = Instant::now();
    let every = Duration::from_millis(a.status_ms.clamp(100, 60_000));
    let mut out = std::io::stdout().lock();
    let must_stop = || stop.load(Ordering::Relaxed) || ts_failed.get().is_some();
    loop {
        let tick = Instant::now();
        while tick.elapsed() < every && !must_stop() && !rx.finished() {
            std::thread::sleep(Duration::from_millis(50));
        }
        if must_stop() {
            break;
        }
        let s = rx.status();
        if a.json {
            // a closed stdout (parent gone) ends the program
            if writeln!(out, "{}", serde_json::to_string(&s)?)
                .and_then(|()| out.flush())
                .is_err()
            {
                break;
            }
        } else {
            let _ = writeln!(
                out,
                "{:6.1}s  {}in {:6.1} dBFS clip {:.4}  {}  SNR {:5.1} dB  CFO {:+8.0} Hz  clk {:+5.1} ppm  TS {:.3} Mbit/s  ok {} bad {}  drops {}{}",
                t0.elapsed().as_secs_f64(),
                match (a.auto, s.bandwidth_mhz > 0.0) {
                    (false, _) => String::new(),
                    (true, false) => "scanning  ".into(),
                    (true, true) => format!("{:.4} MHz / {} MHz  ", s.frequency_mhz, s.bandwidth_mhz),
                },
                s.input_dbfs,
                s.clip_fraction,
                if s.ts_locked { format!("LOCK {}", s.tps) } else if !s.tps.is_empty() { format!("{} {}", if s.standard == "DVB-T2" { "L1" } else { "TPS" }, s.tps) } else { format!("searching ({})", if s.standard.is_empty() { "auto" } else { &s.standard }) },
                s.snr_db,
                s.cfo_hz,
                s.clock_ppm,
                s.ts_mbps,
                s.ok_packets,
                s.bad_packets,
                s.dropped_transfers,
                if s.error.is_empty() { String::new() } else { format!("  ! {}", s.error) },
            );
        }
        if rx.finished() || (a.seconds > 0.0 && t0.elapsed().as_secs_f64() >= a.seconds) {
            break;
        }
    }
    let result = rx.finish();
    if let (Some(e), Some(p)) = (ts_failed.get(), &a.ts_out) {
        anyhow::bail!("cannot write {}: {e}", p.display());
    }
    result.map_err(anyhow::Error::msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_every_parameter() {
        let d = description().expect("describe");
        assert_eq!(d["name"], "datv-hackrf-rx");
        assert_eq!(d["version"], env!("CARGO_PKG_VERSION"));
        let flags: Vec<&str> = d["parameters"]
            .as_array()
            .expect("parameters")
            .iter()
            .filter_map(|p| p["flag"].as_str())
            .collect();
        for f in [
            "--freq",
            "--bw",
            "--standard",
            "--auto",
            "--lna",
            "--vga",
            "--amp",
            "--bias-tee",
            "--udp",
            "--ts-out",
            "--atv-sound",
            "--atv-kbps",
        ] {
            assert!(flags.contains(&f), "{f} missing from {flags:?}");
        }
        let lna = d["parameters"]
            .as_array()
            .and_then(|ps| ps.iter().find(|p| p["flag"] == "--lna"))
            .expect("--lna");
        assert_eq!(lna["default"], 32);
        assert_eq!(lna["step"], 8);
        assert_eq!(lna["unit"], "dB");
    }
}
