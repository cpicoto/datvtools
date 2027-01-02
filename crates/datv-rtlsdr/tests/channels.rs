// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! Synthetic recordings at the RTL-SDR's rate, decoded through the whole receiver.

#[path = "../../datv-hackrf/tests/common/mod.rs"]
mod common;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use datv_hackrf::{IqFormat, Standard};
use datv_rtlsdr::receiver::Source;
use datv_rtlsdr::{RtlReceiver, RtlSettings, RtlStatus, SAMPLE_RATE};

/// Writes `parts` (channel, offset in Hz, level in dB) as rtl_sdr does, unsigned.
fn record(path: &Path, parts: &[(&common::Channel, f64, f64)], seconds: f64) {
    let radio = common::Radio {
        rate: f64::from(SAMPLE_RATE),
        dc: 1.0,
        ..common::Radio::default()
    };
    let parts: Vec<common::Part<'_>> = parts
        .iter()
        .map(|&(channel, offset_hz, snr_db)| common::Part {
            channel,
            offset_hz,
            snr_db,
            at: 0.0,
        })
        .collect();
    let iq = common::capture(radio, &parts, seconds);
    let bytes: Vec<u8> = iq.iter().map(|&v| v as u8 ^ 0x80).collect();
    std::fs::write(path, bytes).expect("write");
}

/// Decodes a recording; `None`: the bandwidth is to be found.
fn decode(path: &Path, bw: Option<f64>) -> (Vec<u8>, RtlStatus) {
    let settings = RtlSettings {
        frequency_mhz: 1265.0,
        bandwidth_mhz: bw.unwrap_or(2.0),
        ..RtlSettings::default()
    };
    let source = Source::File {
        path: path.to_owned(),
        format: IqFormat::Cu8,
        realtime: false,
    };
    let got = Arc::new(Mutex::new(Vec::new()));
    let g2 = got.clone();
    let sink: datv_hackrf::TsSink =
        Box::new(move |p| g2.lock().expect("lock").extend_from_slice(p));
    let rx = match bw {
        Some(_) => RtlReceiver::start(&settings, source, None, sink),
        None => RtlReceiver::start_auto(&settings, source, sink),
    }
    .expect("start");
    let t0 = Instant::now();
    while !rx.finished() {
        assert!(t0.elapsed() < Duration::from_secs(120), "not finished");
        std::thread::sleep(Duration::from_millis(10));
    }
    let st = rx.status();
    assert_eq!(rx.finish(), Ok(()));
    let ts = got.lock().expect("lock").clone();
    (ts, st)
}

/// One channel a little off, given its bandwidth and without.
fn receives(bw: f64, channel: &common::Channel, standard: &str, seconds: f64) {
    let dir = tempfile::tempdir().expect("tmp");
    let path = dir.path().join("cap.cu8");
    let off = 0.03 * bw.min(0.5) * 1e6;
    record(&path, &[(channel, off, 15.0)], seconds);
    for asked in [Some(bw), None] {
        let (ts, st) = decode(&path, asked);
        let what = format!("{bw} MHz {standard}, asked for {asked:?}: {st:?}");
        assert!(st.ts_locked, "{what}");
        assert_eq!(
            (st.bandwidth_mhz, st.standard.as_str()),
            (bw, standard),
            "{what}"
        );
        assert!((st.hardware.cfo_hz - off).abs() < 0.01 * bw * 1e6, "{what}");
        assert_eq!(st.bad_packets, 0, "{what}");
        assert!(ts.len() / 188 > 30, "{} packets, {what}", ts.len() / 188);
        assert_eq!(st.signals.len(), 1, "{what}");
        assert_eq!(st.signals[0].candidates[0].bandwidth_mhz, bw, "{what}");
    }
}

#[test]
fn dvbt_2_mhz() {
    receives(2.0, &common::dvbt(2.0, 1.6, "WIDE"), "DVB-T", 1.6);
}

#[test]
fn dvbt2_2_mhz() {
    receives(2.0, &common::dvbt2(2.0, 1.6), "DVB-T2", 1.6);
}

#[test]
fn dvbt2_1_7_mhz() {
    receives(1.7, &common::dvbt2(1.7, 1.6), "DVB-T2", 1.6);
}

#[test]
fn dvbt_1_mhz() {
    receives(1.0, &common::dvbt(1.0, 2.0, "MIDDLE"), "DVB-T", 2.0);
}

#[test]
fn dvbt_333_khz() {
    receives(0.333, &common::dvbt(0.333, 3.0, "NARROW"), "DVB-T", 3.0);
}

#[test]
fn dvbt2_125_khz() {
    receives(0.125, &common::dvbt2(0.125, 4.0), "DVB-T2", 4.0);
}

#[test]
fn dvbt2_62_khz() {
    receives(0.0625, &common::dvbt2(0.0625, 7.0), "DVB-T2", 7.0);
}

/// The narrowest, as far off as two radios can be at 1265 MHz, and with the radio tuned to the middle
/// of it. With `--bw` the receiver sees after 2 s where it is.
#[test]
fn very_narrow_and_far_off() {
    for (bw, off, seconds) in [
        (0.005, 2_000.0, 52.0),
        (0.0125, -16_500.0, 24.0),
        (0.03125, 15_000.0, 11.0),
        (0.05, 0.0, 7.0),
    ] {
        let channel = common::dvbt2(bw, seconds);
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("cap.cu8");
        record(&path, &[(&channel, off, 15.0)], seconds);
        for asked in [Some(bw), None] {
            let (ts, st) = decode(&path, asked);
            let what = format!("{bw} MHz, asked for {asked:?}: {st:?}");
            assert!(st.ts_locked && st.standard == "DVB-T2", "{what}");
            assert_eq!((st.bandwidth_mhz, st.bad_packets), (bw, 0), "{what}");
            assert!((st.hardware.cfo_hz - off).abs() < 0.01 * bw * 1e6, "{what}");
            assert!(ts.len() / 188 > 30, "{} packets, {what}", ts.len() / 188);
        }
    }
}

#[test]
fn dvbt_25_khz() {
    receives(0.025, &common::dvbt(0.025, 24.0, "NARROW"), "DVB-T", 24.0);
}

/// Of two very narrow channels within what is accepted, the nearer one is received, though it is
/// the weaker.
#[test]
fn the_nearest_very_narrow_channel() {
    let dir = tempfile::tempdir().expect("tmp");
    let path = dir.path().join("cap.cu8");
    let (near, far) = (common::dvbt2(0.0125, 24.0), common::dvbt2(0.0125, 24.0));
    record(
        &path,
        &[(&near, 1_000.0, 13.0), (&far, -14_000.0, 20.0)],
        24.0,
    );
    for asked in [Some(0.0125), None] {
        let (_, st) = decode(&path, asked);
        assert!(st.ts_locked && st.bad_packets == 0, "{asked:?}: {st:?}");
        assert!(
            (st.hardware.cfo_hz - 1_000.0).abs() < 100.0,
            "{asked:?}: {st:?}"
        );
    }
}

/// A stronger signal beside the one asked for is listed and left alone.
#[test]
fn only_the_frequency_asked_for() {
    let dir = tempfile::tempdir().expect("tmp");
    let path = dir.path().join("cap.cu8");
    let (wanted, other) = (
        common::dvbt(0.333, 3.0, "WANTED"),
        common::dvbt(0.5, 3.0, "OTHER"),
    );
    record(&path, &[(&wanted, 0.0, 12.0), (&other, 700e3, 22.0)], 3.0);
    let (ts, st) = decode(&path, None);
    assert!(st.ts_locked && st.bandwidth_mhz == 0.333, "{st:?}");
    assert_eq!(st.signals.len(), 2, "{st:?}");
    assert!((st.signals[0].centre_mhz - 1265.7).abs() < 0.005, "{st:?}");
    assert!(ts.windows(6).any(|w| w == b"WANTED"));
    assert!(!ts.windows(5).any(|w| w == b"OTHER"));
}

/// A channel too wide is refused, with the reason, before anything is opened.
#[test]
fn too_wide() {
    for source in [
        Source::Radio,
        Source::File {
            path: "missing".into(),
            format: IqFormat::Cu8,
            realtime: false,
        },
    ] {
        let settings = RtlSettings {
            bandwidth_mhz: 6.0,
            standard: Standard::DvbT,
            ..RtlSettings::default()
        };
        let r = RtlReceiver::start(&settings, source, None, Box::new(|_| {}));
        let e = r.err().expect("refused").to_string();
        assert!(e.contains("too wide for an RTL-SDR"), "{e}");
    }
}
