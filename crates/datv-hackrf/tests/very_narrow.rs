// SPDX-License-Identifier: GPL-3.0-or-later
//! The channels below 62.5 kHz, 5 kHz being the narrowest: found, and decoded with the width
//! given and without it. Their frames last up to 12 s, so the recordings here are made at a lower
//! rate than the radio's.

mod common;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{capture, dvbt, dvbt2, Channel, Part, Radio};
use datv_dvbt::params::{exact_bw_mhz, native_rate_hz, NARROW_MHZ, VERY_NARROW_MHZ};
use datv_hackrf::auto::{scan_settings, Capture, FileInput, Input, Samples};
use datv_hackrf::detect::{occupied_hz, BANDWIDTHS_MHZ};
use datv_hackrf::{
    HackRfDvbt, HackRfSettings, HackRfStatus, IqFormat, Signal, SignalFinder, Source,
};

const FREQ_MHZ: f64 = 1265.0;
/// How far above the channel the recordings are tuned.
const OFFSET_KHZ: f64 = 300.0;

fn part(channel: &Channel, offset_hz: f64, snr_db: f64) -> Part<'_> {
    Part {
        channel,
        offset_hz,
        snr_db,
        at: 0.0,
    }
}

fn radio(rate: f64) -> Radio {
    Radio {
        rate,
        dc: 4.0,
        imbalance: 0.03,
        ..Radio::default()
    }
}

fn write(iq: &[i8]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tmp");
    let path = dir.path().join("cap.cs8");
    let bytes: Vec<u8> = iq.iter().map(|&v| v as u8).collect();
    std::fs::write(&path, bytes).expect("write");
    (dir, path)
}

/// Runs a receiver to the end of its input: the packets, the last status, and the bandwidths it
/// was set to.
fn run(start: impl FnOnce(datv_hackrf::TsSink) -> HackRfDvbt) -> (Vec<u8>, HackRfStatus, Vec<f64>) {
    let got = Arc::new(Mutex::new(Vec::<u8>::new()));
    let g2 = got.clone();
    let rx = start(Box::new(move |p| {
        g2.lock().expect("lock").extend_from_slice(p)
    }));
    let t0 = Instant::now();
    let mut seen = Vec::new();
    loop {
        let done = rx.finished();
        let bw = rx.status().bandwidth_mhz;
        if bw > 0.0 && seen.last() != Some(&bw) {
            seen.push(bw);
        }
        if done {
            break;
        }
        assert!(t0.elapsed() < Duration::from_secs(120), "still running");
        std::thread::sleep(Duration::from_millis(1));
    }
    let st = rx.status();
    assert_eq!(rx.finish(), Ok(()));
    let ts = got.lock().expect("lock").clone();
    (ts, st, seen)
}

/// A recording of a radio that takes the very narrow channels, at a lower rate.
struct Recording(FileInput);

impl Input for Recording {
    fn name(&self) -> String {
        self.0.name()
    }
    fn capture(&self) -> Capture {
        self.0.capture()
    }
    fn very_narrow(&self) -> bool {
        true
    }
    fn next(&mut self) -> Result<Samples, String> {
        self.0.next()
    }
    fn mark(&mut self) -> Option<u64> {
        self.0.mark()
    }
    fn rewind(&mut self, mark: u64) -> Result<(), String> {
        self.0.rewind(mark)
    }
}

/// `--auto` on a recording at `rate`, tuned [`OFFSET_KHZ`] above the frequency.
fn auto(iq: &[i8], rate: f64) -> (Vec<u8>, HackRfStatus, Vec<f64>) {
    let (_dir, path) = write(iq);
    let c = Capture {
        rate_hz: rate,
        center_mhz: FREQ_MHZ + OFFSET_KHZ / 1e3,
        filter_hz: (0.9 * rate) as u32,
    };
    let file = FileInput::with_capture(c, path, IqFormat::Cs8, false, false).expect("file");
    let settings = HackRfSettings {
        frequency_mhz: FREQ_MHZ,
        ..HackRfSettings::default()
    };
    run(|sink| {
        HackRfDvbt::start_auto_input(settings, Box::new(Recording(file)), "HackRF", sink)
            .expect("start")
    })
}

/// `--bw` on a recording at `decimation` times the native rate.
fn fixed(iq: &[i8], bw: f64, decimation: usize) -> (Vec<u8>, HackRfStatus, Vec<f64>) {
    let (_dir, path) = write(iq);
    let settings = HackRfSettings {
        frequency_mhz: FREQ_MHZ,
        bandwidth_mhz: bw,
        tuning_offset_khz: OFFSET_KHZ,
        decimation: Some(decimation),
        ..HackRfSettings::default()
    };
    let source = Source::File {
        path,
        format: IqFormat::Cs8,
        realtime: false,
        repeat: false,
    };
    run(|sink| HackRfDvbt::start(settings, source, None, sink).expect("start"))
}

/// About 0.9 Msps.
fn decimation(bw: f64) -> usize {
    (0.8 / exact_bw_mhz(bw)).round() as usize
}

/// Seconds that `samples` at the native rate take.
fn seconds(bw: f64, samples: f64) -> f64 {
    samples / native_rate_hz(bw)
}

/// Every width with the width given, both standards, on its frequency and as far off as two
/// radios are apart: several times what the demodulators find by themselves.
#[test]
fn decodes_with_the_width_given() {
    for bw in VERY_NARROW_MHZ {
        let d = decimation(bw);
        let rate = native_rate_hz(bw) * d as f64;
        for (standard, off_hz) in [
            ("DVB-T2", 0.05 * bw * 1e6),
            ("DVB-T2", -4_500.0),
            ("DVB-T", 4_500.0),
        ] {
            // (the front end is moved after two spectra of 1 s)
            let secs = 2.5 + seconds(bw, if standard == "DVB-T" { 650e3 } else { 280e3 });
            let ch = if standard == "DVB-T" {
                dvbt(bw, secs, "NARROW")
            } else {
                dvbt2(bw, secs)
            };
            let iq = capture(
                radio(rate),
                &[part(&ch, off_hz - OFFSET_KHZ * 1e3, 15.0)],
                secs,
            );
            let (ts, st, _) = fixed(&iq, bw, d);
            let what = format!(
                "{bw} {standard} {off_hz}: {} packets, {st:?}",
                ts.len() / 188
            );
            assert!(st.ts_locked && st.bad_packets == 0, "{what}");
            assert_eq!(st.standard, standard, "{what}");
            assert!((st.cfo_hz - off_hz).abs() < 0.01 * bw * 1e6, "{what}");
            assert!(ts.len() / 188 > 20, "{what}");
        }
    }
}

/// The same with nothing given but the frequency.
#[test]
fn finds_and_decodes() {
    for bw in VERY_NARROW_MHZ {
        let rate = native_rate_hz(bw) * decimation(bw) as f64;
        for (standard, off_hz) in [("DVB-T2", -4_000.0), ("DVB-T", 2_000.0)] {
            let secs = 1.0 + seconds(bw, if standard == "DVB-T" { 500e3 } else { 280e3 });
            let ch = if standard == "DVB-T" {
                dvbt(bw, secs, "NARROW")
            } else {
                dvbt2(bw, secs)
            };
            let parts = [part(&ch, off_hz - OFFSET_KHZ * 1e3, 15.0)];
            let (ts, st, seen) = auto(&capture(radio(rate), &parts, secs), rate);
            let what = format!("{bw} {standard}: {} packets, {st:?}", ts.len() / 188);
            assert_eq!(seen, [bw], "{what}");
            assert!(st.ts_locked && st.bad_packets == 0, "{what}");
            assert_eq!(st.standard, standard, "{what}");
            assert_eq!(st.frequency_mhz, FREQ_MHZ);
            assert!((st.cfo_hz - off_hz).abs() < 0.01 * bw * 1e6, "{what}");
            assert!(ts.len() / 188 > 20, "{what}");
        }
    }
}

/// A recording of a HackRF at its own rate, as `datv-hackrf-rx --auto --iq-file` reads it.
#[test]
fn finds_one_in_a_recording_at_the_radios_rate() {
    let secs = 1.0 + seconds(0.05, 230e3);
    let ch = dvbt2(0.05, secs);
    let iq = capture(radio(64e6 / 7.0), &[part(&ch, -1.747e6, 15.0)], secs);
    let (_dir, path) = write(&iq);
    let settings = HackRfSettings {
        frequency_mhz: FREQ_MHZ,
        ..HackRfSettings::default()
    };
    let source = Source::File {
        path,
        format: IqFormat::Cs8,
        realtime: false,
        repeat: false,
    };
    let (ts, st, seen) = run(|sink| HackRfDvbt::start_auto(settings, source, sink).expect("start"));
    assert_eq!(seen, [0.05], "{st:?}");
    assert!(st.ts_locked && st.bad_packets == 0, "{st:?}");
    assert!((st.cfo_hz - 3_000.0).abs() < 100.0, "{st:?}");
    assert!(ts.len() / 188 > 20, "{}", ts.len() / 188);
}

/// Trying a very narrow channel can take most of a minute: a signal of another width that takes
/// its place meanwhile is not kept waiting.
#[test]
fn a_wider_signal_is_not_kept_waiting() {
    let rate = 64e6 / 7.0 / 8.0;
    // no demodulator follows it
    let mut never = dvbt(0.0125, 3.0, "NEVER");
    let mut seed = 1u32;
    for c in never.iq.chunks_mut(300) {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let turn = datv_dvbt::Complex32::from_polar(1.0, (seed >> 16) as f32);
        c.iter_mut().for_each(|v| *v = v.conj() * turn);
    }
    let wide = dvbt(0.25, 9.0, "WIDE");
    let mut parts = [
        part(&never, -OFFSET_KHZ * 1e3, 18.0),
        part(&wide, -OFFSET_KHZ * 1e3, 15.0),
    ];
    parts[1].at = 3.0;
    let (_dir, path) = write(&capture(radio(rate), &parts, 12.0));
    let c = Capture {
        rate_hz: rate,
        center_mhz: FREQ_MHZ + OFFSET_KHZ / 1e3,
        filter_hz: (0.9 * rate) as u32,
    };
    // played once, as from a radio
    struct Once(Recording);
    impl Input for Once {
        fn name(&self) -> String {
            self.0.name()
        }
        fn capture(&self) -> Capture {
            self.0.capture()
        }
        fn very_narrow(&self) -> bool {
            true
        }
        fn next(&mut self) -> Result<Samples, String> {
            self.0.next()
        }
    }
    let file = FileInput::with_capture(c, path, IqFormat::Cs8, false, false).expect("file");
    let settings = HackRfSettings {
        frequency_mhz: FREQ_MHZ,
        ..HackRfSettings::default()
    };
    let (ts, st, seen) = run(|sink| {
        HackRfDvbt::start_auto_input(settings, Box::new(Once(Recording(file))), "HackRF", sink)
            .expect("start")
    });
    assert_eq!(seen, [0.0125, 0.25], "{st:?}");
    assert!(st.ts_locked && st.standard == "DVB-T", "{st:?}");
    assert!(!ts.is_empty());
}

/// The results for `iq` around the radio's tuning, with and without the very narrow channels.
fn both(iq: &[i8], rate: f64, near_mhz: f64) -> Vec<(Vec<Signal>, Vec<Signal>)> {
    let mut with = SignalFinder::new(rate, FREQ_MHZ, 14.0).near(near_mhz);
    let mut without = SignalFinder::new(rate, FREQ_MHZ, 14.0);
    iq.chunks(2 * with.period())
        .filter_map(|p| Some((with.feed_i8(p)?, without.feed_i8(p)?)))
        .collect()
}

fn scan_rate() -> f64 {
    let t = scan_settings(&HackRfSettings::default())
        .tune()
        .expect("tune");
    f64::from(t.rate_hz) / f64::from(t.rate_div)
}

/// At the rate the radio scans at, from weak to strong.
#[test]
fn every_width_is_recognised() {
    let rate = scan_rate();
    for bw in VERY_NARROW_MHZ {
        for (t2, snr_db) in [(false, 3.0), (true, 12.0), (true, 40.0)] {
            // (without the first symbols of a DVB-T2 frame, as P1 is narrower than the rest)
            let mut ch = if t2 {
                dvbt2(bw, 0.51)
            } else {
                dvbt(bw, 0.51, "TEST")
            };
            if t2 {
                ch.iq.drain(..4096);
            }
            let offset = -1.75e6 + 3_100.0;
            let iq = capture(radio(rate), &[part(&ch, offset, snr_db)], 0.51);
            let results = both(&iq, rate, FREQ_MHZ - 1.75);
            assert_eq!(results.len(), 2);
            for (with, without) in results {
                assert!(without.is_empty(), "{without:?}");
                let [s] = with.as_slice() else {
                    panic!("{bw} at {snr_db} dB: {with:?}");
                };
                assert_eq!(s.candidates.len(), 1);
                assert_eq!(s.candidates[0].bandwidth_mhz, bw);
                let off = (s.centre_mhz - FREQ_MHZ) * 1e6 - offset;
                assert!(off.abs() < 0.02 * bw * 1e6, "{bw}: {off} Hz off");
                let width = s.occupied_mhz * 1e6 / occupied_hz(bw) - 1.0;
                assert!(width.abs() < 0.08, "{bw} at {snr_db} dB: {s:?}");
            }
        }
    }
}

/// Channels as strong on both sides, at the closest spacing there may be, do not hide the one on
/// the frequency.
#[test]
fn neighbours_do_not_hide_one() {
    let rate = scan_rate();
    for bw in VERY_NARROW_MHZ {
        for snr_db in [if bw < 0.01 { 8.0 } else { 4.0 }, 25.0] {
            for spacing in [1.2, 1.5] {
                let mut ch = [dvbt(bw, 1.5, "A"), dvbt(bw, 1.52, "B"), dvbt(bw, 1.54, "C")];
                // (the first symbol is nearly an impulse, and a result takes in less than one at 5 kHz)
                for (k, c) in ch.iter_mut().enumerate() {
                    c.iq.drain(..2600 + 500 * k);
                }
                let step = spacing * bw * 1e6;
                let parts = [
                    part(&ch[0], -1.75e6, snr_db),
                    part(&ch[1], -1.75e6 - step, snr_db),
                    part(&ch[2], -1.75e6 + step, snr_db),
                ];
                for (with, _) in both(&capture(radio(rate), &parts, 0.51), rate, FREQ_MHZ - 1.75) {
                    let on = with.iter().any(|s| {
                        s.candidates[0].bandwidth_mhz == bw
                            && (s.centre_mhz - FREQ_MHZ + 1.75).abs() < 0.03 * bw
                    });
                    assert!(on, "{bw} at {snr_db} dB, {spacing} widths apart: {with:?}");
                }
            }
        }
    }
}

/// Looking for the very narrow channels changes nothing about the others, also with echoes that
/// cut notches into them, and finds none in noise and carriers.
#[test]
fn the_other_widths_are_found_as_before() {
    let rate = scan_rate();
    for &bw in NARROW_MHZ.iter().chain(&BANDWIDTHS_MHZ) {
        // notches every 48 and 25 kHz: they matter where few fit in the channel
        let echoes: &[f64] = if bw <= 1.0 {
            &[0.0, 21.0, 40.0]
        } else {
            &[0.0]
        };
        for &echo_us in echoes {
            let mut ch = if bw == 1.7 {
                dvbt2(bw, 0.51)
            } else {
                dvbt(bw, 0.51, "TEST")
            };
            let late = (echo_us * 1e-6 * ch.native).round() as usize;
            if late > 0 {
                for i in (late..ch.iq.len()).rev() {
                    let e = ch.iq[i - late];
                    ch.iq[i] += e * 0.8;
                }
            }
            let iq = capture(radio(rate), &[part(&ch, -1.75e6, 12.0)], 0.51);
            for (with, without) in both(&iq, rate, FREQ_MHZ - 1.75) {
                assert_eq!(with, without, "{bw} MHz, echo {echo_us} us");
            }
        }
    }
    for seed in 0..4 {
        let r = Radio {
            carriers: &[(-1.75e6, 40.0), (-1.745e6, 0.4), (-1.738e6, 0.4)],
            seed,
            ..radio(rate)
        };
        let r = if seed % 2 == 0 {
            r
        } else {
            Radio { carriers: &[], ..r }
        };
        for (with, _) in both(&capture(r, &[], 0.8), rate, FREQ_MHZ - 1.75) {
            assert!(with.is_empty(), "seed {seed}: {with:?}");
        }
    }
}
