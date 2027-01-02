// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto. Based on OnAir by Kristijonas Adomaitis - https://on-air.dev

//! Receives DVB-T, DVB-T2 or analogue television with a Pluto+ or ADALM-Pluto, whose I/Q samples it
//! reads over the network (or from an IQ recording), and writes the transport stream to a file and/or UDP,
//! printing the receiver status every second.
//!
//! ```text
//! datv-pluto-rx --freq 435.25 --bw 2 --udp 127.0.0.1:5600
//! datv-pluto-rx --freq 1265 --auto                       # find the bandwidth and standard
//! datv-pluto-rx --record capture.cs8 --seconds 20       # a capture to send for analysis
//! datv-pluto-rx --iq-file capture.cs8 --ts-out out.ts   # decode a capture
//! ```

use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use clap::error::ErrorKind;
use clap::parser::ValueSource;
use clap::{CommandFactory, FromArgMatches, Parser};
use datv_hackrf::atv::{Sound, AM_WIDTH_MHZ, VIDEO_KBPS};
use datv_hackrf::program::{stop_on_ctrl_c, stop_with_stdin, ts_sink, udp_output, voice_to_mp2};
use datv_hackrf::{would_overwrite, IqFormat, Wanted};
use datv_pluto::receiver::{
    Source, AM_OFFSET_KHZ, DEFAULT_HOST, FM_WIDTH_MHZ, FREQUENCY_MHZ, GAIN_DB,
};
use datv_pluto::{probe, PlutoError, PlutoReceiver, PlutoSettings, PlutoStatus};

const NOTICE: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    "\nGPL-3.0-or-later. DVB-T receiver ported from OnAir",
    "\nBased on OnAir by Kristijonas Adomaitis - https://on-air.dev",
    "\nOnAir contributors: https://github.com/adswill/OnAir-SDR/blob/main/CONTRIBUTORS.md",
    "\nDVB-T2 receiver ported from the WW7ATS DVB-T2 firmware (tezuka_fw, cpicoto) and OnAir's T2 library",
    "\nCodec 2 decoder ported from Codec 2 by David Rowe and contributors (LGPL-2.1) - https://github.com/drowe67/codec2"
);

#[derive(Parser, Debug)]
#[command(name = "datv-pluto-rx", version = NOTICE, about = "Pluto+ DVB-T / DVB-T2 / FM-ATV / AM-ATV receiver over the network (datvtools)", long_about = None,
          after_help = "Based on OnAir by Kristijonas Adomaitis - https://on-air.dev\nOnAir contributors: https://github.com/adswill/OnAir-SDR/blob/main/CONTRIBUTORS.md")]
struct Args {
    /// Channel centre in MHz, 70 to 6000 (325 to 3800 unless the radio's range was opened).
    #[arg(long, default_value_t = 435.25)]
    freq: f64,
    /// Channel bandwidth in MHz, 1 to 8 (1.7 is DVB-T2 only), or a narrow channel:
    /// 0.0625, 0.125, 0.25, 0.333, 0.5 or 0.667. With --standard fm: the width of the channel
    /// filter, 4 to 17, and 12 when not given.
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
    /// it goes away. Signals on other frequencies are not decoded. --bw only says how an
    /// --iq-file was made.
    #[arg(long, conflicts_with = "record")]
    auto: bool,
    /// Gain in dB, up to 71 to 77 depending on the frequency. Left out: the radio sets it.
    #[arg(long, allow_negative_numbers = true)]
    gain: Option<f64>,
    /// The receiver input used: 1 or 2.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=2))]
    input: u8,
    /// Tune the radio this many kHz above the channel.
    #[arg(long, default_value_t = 0.0, allow_negative_numbers = true)]
    offset_khz: f64,
    /// Radio clock error in ppm.
    #[arg(long, default_value_t = 0.0, allow_negative_numbers = true)]
    ppm: f64,
    /// Name or address of the radio on the network, with :port if it is not 30431.
    #[arg(long, default_value = DEFAULT_HOST)]
    host: String,
    /// Decode an IQ recording instead of a radio, made with the same --bw, --freq and
    /// --offset-khz, e.g. by --record.
    #[arg(long)]
    iq_file: Option<PathBuf>,
    /// Format of --iq-file (--record writes cs8).
    #[arg(long, value_enum, default_value_t = IqFormat::Cs8)]
    iq_format: IqFormat,
    /// Play --iq-file at the radio's pace instead of as fast as possible.
    #[arg(long)]
    realtime: bool,
    /// Also write the radio samples here, rounded to signed 8-bit I/Q.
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
    /// Look for a radio at --host, print it and exit.
    #[arg(long)]
    list: bool,
    /// Print the status as JSON lines (with the input spectrum: 1024 bins in dBFS).
    #[arg(long)]
    json: bool,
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
        Wanted::Fm => (FM_WIDTH_MHZ, 0.0),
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
    let e = |flag, unit, min, max| Extra {
        flag,
        unit: Some(unit),
        min,
        max,
        step: None,
        live: false,
    };
    let (lowest, highest) = (*FREQUENCY_MHZ.start(), *FREQUENCY_MHZ.end());
    let extras = [
        e("freq", "MHz", Some(lowest), Some(highest)),
        e("bw", "MHz", Some(0.0625), Some(17.0)),
        e("gain", "dB", Some(*GAIN_DB.start()), Some(*GAIN_DB.end())),
        e(
            "atv-kbps",
            "kbit/s",
            Some(f64::from(*VIDEO_KBPS.start())),
            Some(f64::from(*VIDEO_KBPS.end())),
        ),
        e("offset-khz", "kHz", None, None),
        e("ppm", "ppm", None, None),
        e("seconds", "s", Some(0.0), None),
        e("status-ms", "ms", Some(100.0), Some(60_000.0)),
    ];
    let about = About {
        hardware: "Pluto",
        status_version: 1,
        outputs: &["udp", "ts-out"],
        spectrum: true,
        constellation: false,
    };
    describe(&Args::command(), &about, &extras)
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let Err(e) = run(&arguments()) else {
        return ExitCode::SUCCESS;
    };
    eprintln!("Error: {e:#}");
    // docs/CLI.md, "Exit codes"
    ExitCode::from(match e.downcast_ref::<PlutoError>() {
        Some(PlutoError::NotFound(_)) => 3,
        _ => 1,
    })
}

fn run(a: &Args) -> anyhow::Result<()> {
    if a.describe {
        println!("{}", serde_json::to_string_pretty(&description()?)?);
        return Ok(());
    }
    if a.list {
        if let Some(d) = probe(&a.host)? {
            if a.json {
                println!("{}", serde_json::to_string(&d)?);
            } else {
                println!("{} ({}, firmware {})", d.bus, d.name, d.firmware);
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
    let settings = PlutoSettings {
        frequency_mhz: a.freq,
        bandwidth_mhz: a.bw,
        standard: a.standard.digital(),
        atv: a.standard.atv(a.auto, a.atv_sound, a.atv_kbps),
        gain_db: a.gain,
        input: a.input,
        tuning_offset_khz: a.offset_khz,
        ppm: a.ppm,
        host: a.host.clone(),
    };
    // before an existing output is emptied for a receiver that cannot start
    settings.check(a.auto)?;
    if a.iq_file.is_some() {
        // --bw says how it was made, also with --auto
        settings.check_recording()?;
    }
    let source = match &a.iq_file {
        Some(p) => Source::File {
            path: p.clone(),
            format: a.iq_format,
            realtime: a.realtime,
        },
        None => Source::Radio,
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
    // set by Ctrl+C or when the parent program is gone; before the radio is set up, so that no
    // Ctrl+C can miss the clean stop, which puts its settings back
    let stop = Arc::new(AtomicBool::new(false));
    stop_on_ctrl_c(stop.clone())?;
    let rx = if a.auto {
        PlutoReceiver::start_auto(&settings, source, sink)?
    } else {
        PlutoReceiver::start(&settings, source, a.record.clone(), sink)?
    };
    if a.stdin_watch {
        stop_with_stdin(stop.clone());
    }
    let every = Duration::from_millis(a.status_ms.clamp(100, 60_000));
    let mut out = std::io::stdout().lock();
    let must_stop = || stop.load(Ordering::Relaxed) || ts_failed.get().is_some();
    let started = Instant::now();
    let time_is_up = || a.seconds > 0.0 && started.elapsed().as_secs_f64() >= a.seconds;
    loop {
        let tick = Instant::now();
        while tick.elapsed() < every && !must_stop() && !rx.finished() && !time_is_up() {
            std::thread::sleep(Duration::from_millis(50));
        }
        if must_stop() {
            break;
        }
        let ended = rx.finished();
        let s = rx.status();
        let line = if a.json {
            serde_json::to_string(&s)?
        } else {
            text(&s, a.auto)
        };
        // a closed stdout (parent gone) ends the program
        if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
            break;
        }
        if ended || time_is_up() {
            break;
        }
    }
    let result = rx.finish();
    if let (Some(e), Some(p)) = (ts_failed.get(), &a.ts_out) {
        anyhow::bail!("cannot write {}: {e}", p.display());
    }
    result.map_err(anyhow::Error::msg)
}

/// The status for people.
fn text(s: &PlutoStatus, auto: bool) -> String {
    let channel = match (auto, s.bandwidth_mhz > 0.0) {
        (false, _) => String::new(),
        (true, false) => "scanning  ".into(),
        (true, true) => format!("{:.4} MHz / {} MHz  ", s.frequency_mhz, s.bandwidth_mhz),
    };
    let state = match (s.ts_locked, s.tps.is_empty()) {
        (true, _) => format!("LOCK {}", s.tps),
        (false, false) => format!("seen {}", s.tps),
        (false, true) => "searching".into(),
    };
    let error = match s.error.as_str() {
        "" => String::new(),
        e => format!("  ! {e}"),
    };
    let h = &s.hardware;
    let gain = h
        .gain_db
        .map_or_else(String::new, |g| format!("gain {g:.1} dB  "));
    format!(
        "{:6.1}s  {channel}{gain}in {:6.1} dBFS clip {:.4}  {state}  SNR {:5.1} dB  CFO {:+8.0} Hz  clk {:+5.1} ppm  TS {:.3} Mbit/s  ok {} bad {}  drops {}{error}",
        s.t_s,
        h.input_dbfs,
        h.clip_fraction,
        s.snr_db,
        h.cfo_hz,
        h.clock_ppm,
        s.ts_mbps,
        s.ok_packets,
        s.bad_packets,
        h.dropped_transfers,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_every_parameter() {
        let d = description().expect("describe");
        assert_eq!(d["name"], "datv-pluto-rx");
        assert_eq!(d["hardware"], "Pluto");
        let params = d["parameters"].as_array().expect("parameters");
        let find = |f: &str| {
            params
                .iter()
                .find(|p| p["flag"] == f)
                .unwrap_or_else(|| panic!("{f} missing"))
        };
        for f in [
            "--freq",
            "--standard",
            "--auto",
            "--host",
            "--input",
            "--udp",
            "--ts-out",
        ] {
            find(f);
        }
        assert_eq!(find("--bw")["max"], 17);
        assert_eq!(find("--gain")["type"], "number");
        assert!(find("--gain").get("default").is_none());
    }
}
