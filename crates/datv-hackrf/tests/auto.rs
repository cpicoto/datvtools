// SPDX-License-Identifier: GPL-3.0-or-later
//! `start_auto` on synthetic recordings: the receiver is told how the recording was
//! made and nothing about what is in it. (Its radio side is tested in `src/auto.rs`.)

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{capture, dvbt, dvbt2, Part, Radio};
use datv_hackrf::{HackRfDvbt, HackRfSettings, HackRfStatus, IqFormat, Source, Standard};

fn part(channel: &common::Channel, offset_hz: f64, snr_db: f64) -> Part<'_> {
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

/// Receives `iq`, recorded with `settings`; returns the packets, the last status, and every
/// channel tried in order (MHz, bandwidth).
fn receive(iq: &[i8], settings: HackRfSettings) -> (Vec<u8>, HackRfStatus, Vec<(f64, f64)>) {
    let dir = tempfile::tempdir().expect("tmp");
    let path = dir.path().join("cap.cs8");
    let bytes: Vec<u8> = iq.iter().map(|&v| v as u8).collect();
    std::fs::write(&path, bytes).expect("write");
    let got = Arc::new(Mutex::new(Vec::<u8>::new()));
    let g2 = got.clone();
    let rx = HackRfDvbt::start_auto(
        settings,
        Source::File {
            path,
            format: IqFormat::Cs8,
            realtime: false,
            repeat: false,
        },
        Box::new(move |p| g2.lock().expect("lock").extend_from_slice(p)),
    )
    .expect("start");
    let t0 = Instant::now();
    let mut seen: Vec<(f64, f64)> = Vec::new();
    loop {
        let done = rx.finished();
        let s = rx.status();
        let now = (s.frequency_mhz, s.bandwidth_mhz);
        if s.bandwidth_mhz > 0.0 && seen.last() != Some(&now) {
            seen.push(now);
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

fn has(ts: &[u8], name: &[u8]) -> bool {
    ts.chunks_exact(188)
        .any(|p| p.windows(name.len()).any(|w| w == name))
}

/// 2 MHz DVB-T, as far from the frequency asked for as a cheap clock puts it.
#[test]
fn decodes_a_dvbt_channel_a_little_off() {
    let s = HackRfSettings::default();
    let ch = dvbt(2.0, 1.2, "OFFSET");
    let iq = capture(radio(64e6 / 7.0), &[part(&ch, -1.73e6, 18.0)], 1.2);
    let (ts, st, seen) = receive(&iq, s);
    assert_eq!(seen.len(), 1, "one attempt: {seen:?}");
    assert_eq!(st.frequency_mhz, 435.25);
    assert!((st.cfo_hz - 20e3).abs() < 200.0, "{st:?}");
    assert_eq!((st.bandwidth_mhz, st.standard.as_str()), (2.0, "DVB-T"));
    assert!(st.ts_locked && st.bad_packets == 0, "{st:?}");
    assert!(has(&ts, b"OFFSET"));
    assert_eq!(st.signals.len(), 1, "{:?}", st.signals);
    // all but the start: no signal is lost to the scan
    let expect = 1.2 * 1_244_118.0 / 1504.0;
    assert!(ts.len() as f64 / 188.0 > 0.7 * expect, "{}", ts.len() / 188);
}

/// 1.7 MHz DVB-T2 in a recording made for 2 MHz, whose rate is no multiple of its own.
#[test]
fn decodes_dvbt2_at_1_7_mhz() {
    let ch = dvbt2(1.7, 1.2);
    let iq = capture(radio(64e6 / 7.0), &[part(&ch, -1.75e6, 18.0)], 1.2);
    let (ts, st, seen) = receive(&iq, HackRfSettings::default());
    assert_eq!(seen.len(), 1, "one attempt: {seen:?}");
    assert_eq!((st.bandwidth_mhz, st.standard.as_str()), (1.7, "DVB-T2"));
    assert!(st.ts_locked && st.bad_packets == 0, "{st:?}");
    assert!(ts.len() / 188 > 500, "{}", ts.len() / 188);
    // asked for DVB-T only, there is nothing to try
    let dvbt_only = HackRfSettings {
        standard: Standard::DvbT,
        ..HackRfSettings::default()
    };
    let (ts, st, seen) = receive(&iq, dvbt_only);
    assert!(ts.is_empty() && seen.is_empty());
    assert_eq!((st.bandwidth_mhz, st.standard.as_str()), (0.0, "searching"));
    assert_eq!(st.signals.len(), 1);
}

/// Both ends of what counts as on the frequency, for both standards and several widths.
#[test]
fn decodes_as_far_off_as_it_accepts() {
    // recorded for the widest of them, 13.7 Msps
    let settings = HackRfSettings {
        bandwidth_mhz: 6.0,
        ..HackRfSettings::default()
    };
    for (bw, off, seconds) in [(0.125, 9e3, 6.0), (1.0, 45e3, 1.5), (6.0, 45e3, 1.0)] {
        for (ch, off) in [(dvbt(bw, seconds, "FAR"), off), (dvbt2(bw, seconds), -off)] {
            let parts = [part(&ch, -1.75e6 + off, 18.0)];
            let iq = capture(radio(96e6 / 7.0), &parts, seconds);
            let (_, st, seen) = receive(&iq, settings.clone());
            assert_eq!(seen, [(435.25, bw)], "{off}: {st:?}");
            assert!(st.ts_locked && st.bad_packets == 0, "{off}: {st:?}");
        }
    }
}

/// The signal goes away and another of the same width comes up 100 kHz beside it at once: the
/// demodulator, still running, would find that one, but it is not on the frequency asked for.
#[test]
fn does_not_slip_to_a_signal_beside_it() {
    let settings = HackRfSettings {
        bandwidth_mhz: 6.0,
        ..HackRfSettings::default()
    };
    for t2 in [true, false] {
        let make = |seconds, name| {
            if t2 {
                dvbt2(6.0, seconds)
            } else {
                dvbt(6.0, seconds, name)
            }
        };
        let (on, beside) = (make(1.0, "ON"), make(1.5, "BESIDE"));
        let mut parts = [part(&on, -1.75e6, 18.0), part(&beside, -1.65e6, 18.0)];
        parts[1].at = 1.02;
        let iq = capture(radio(96e6 / 7.0), &parts, 2.5);
        let (both, st, seen) = receive(&iq, settings.clone());
        assert_eq!(seen, [(435.25, 6.0)], "{st:?}");
        assert!(!st.ts_locked, "DVB-T2 {t2}: {st:?}");
        let iq = capture(radio(96e6 / 7.0), &parts[..1], 1.1);
        let (alone, ..) = receive(&iq, settings.clone());
        assert!(!alone.is_empty());
        let extra = both.len() as f64 / alone.len() as f64;
        assert!((0.9..1.1).contains(&extra), "DVB-T2 {t2}: {extra}");
        assert!(!has(&both, b"BESIDE"));
    }
}

/// Two channels in one recording: both are reported, but only the one on the frequency asked for
/// is decoded, though it is the weaker. Without it, nothing is.
#[test]
fn stays_on_the_frequency_asked_for() {
    let (a, b) = (dvbt(2.0, 1.0, "WEAKER"), dvbt(1.0, 1.0, "STRONGER"));
    let parts = [part(&a, -1.75e6, 13.0), part(&b, 1.6e6, 20.0)];
    let iq = capture(radio(64e6 / 7.0), &parts, 1.0);
    let (ts, st, seen) = receive(&iq, HackRfSettings::default());
    assert_eq!(seen.len(), 1, "one attempt: {seen:?}");
    assert_eq!((st.frequency_mhz, st.bandwidth_mhz), (435.25, 2.0));
    assert!(has(&ts, b"WEAKER") && !has(&ts, b"STRONGER"));
    let found: Vec<f64> = st
        .signals
        .iter()
        .map(|s| s.candidates[0].bandwidth_mhz)
        .collect();
    assert_eq!(found, [1.0, 2.0]);
    let iq = capture(radio(64e6 / 7.0), &parts[1..], 1.0);
    let (ts, st, seen) = receive(&iq, HackRfSettings::default());
    assert!(ts.is_empty() && seen.is_empty(), "{seen:?}");
    assert_eq!((st.standard.as_str(), st.signals.len()), ("searching", 1));
}

/// The narrowest channel, in a recording made for a wide one, 4 kHz off: found, cut out with
/// the resampler, decoded. The same recording gives the same bytes again.
#[test]
fn decodes_a_62_khz_dvbt2_channel() {
    let ch = dvbt2(0.0625, 7.0);
    let iq = capture(radio(64e6 / 7.0), &[part(&ch, -1.746e6, 20.0)], 7.0);
    let (ts, st, seen) = receive(&iq, HackRfSettings::default());
    assert_eq!(seen.len(), 1, "one attempt: {seen:?}");
    assert_eq!((st.bandwidth_mhz, st.standard.as_str()), (0.0625, "DVB-T2"));
    assert!(st.ts_locked && st.bad_packets == 0, "{st:?}");
    assert!(ts.len() / 188 >= 60, "{}", ts.len() / 188);
    assert!(receive(&iq, HackRfSettings::default()).0 == ts);
}

/// The transmitter changes its bandwidth and standard: the receiver follows. A block of noise as
/// wide as a channel, on the same frequency before that, never locks, and does not keep it from
/// them.
#[test]
fn goes_on_to_the_next_signal() {
    let first = dvbt(0.333, 2.5, "FIRST");
    let second = dvbt2(0.25, 3.2);
    let mut jammer = dvbt(1.0, 1.0, "NOISE");
    let mut s = 1u32;
    for v in jammer.iq.iter_mut() {
        // a random sign each sample would spread it: turn every 1000th of a second at random
        s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        if s >> 24 < 2 {
            s ^= 1 << 31;
        }
        if s >> 31 == 1 {
            *v = v.conj();
        }
    }
    let mut parts = [
        part(&jammer, -1.75e6, 22.0),
        part(&first, -1.75e6, 17.0),
        part(&second, -1.75e6, 17.0),
    ];
    parts[1].at = 1.2;
    parts[2].at = 8.0;
    let iq = capture(radio(64e6 / 7.0), &parts, 11.0);
    let (ts, st, seen) = receive(&iq, HackRfSettings::default());
    let widths: Vec<f64> = seen.iter().map(|&(_, bw)| bw).collect();
    assert_eq!(widths, [1.0, 0.333, 0.25], "{seen:?}");
    assert!(has(&ts, b"FIRST"));
    assert_eq!(st.standard, "DVB-T2");
    assert!(st.ts_locked && st.ok_packets > 50, "{st:?}");
}

/// The 8K mode in a narrow channel takes longer to lock than a bandwidth is tried otherwise.
#[test]
fn waits_for_the_8k_mode_in_a_narrow_channel() {
    let ch = common::dvbt_mode(0.333, 6.0, "LONG", datv_dvbt::params::MODE_8K);
    let iq = capture(radio(64e6 / 7.0), &[part(&ch, -1.75e6, 18.0)], 6.0);
    let (_, st, seen) = receive(&iq, HackRfSettings::default());
    assert_eq!(seen.len(), 1, "one attempt: {seen:?}");
    assert!(st.ts_locked && st.tps.starts_with("8K"), "{st:?}");
}

/// A width between two bandwidths: both are tried, each from where the signal began, so that
/// one second of recording is enough. Then the scan goes on.
#[test]
fn tries_every_bandwidth_that_fits() {
    let ch = dvbt2(1.56, 1.0);
    let iq = capture(radio(64e6 / 7.0), &[part(&ch, -1.75e6, 18.0)], 1.0);
    let (ts, st, seen) = receive(&iq, HackRfSettings::default());
    let widths: Vec<f64> = seen.iter().map(|&(_, bw)| bw).collect();
    assert_eq!(widths, [1.7, 1.5], "{seen:?}");
    assert!(ts.is_empty());
    assert_eq!((st.bandwidth_mhz, st.standard.as_str()), (0.0, "searching"));
    assert_eq!(st.signals.len(), 1, "still reported: {:?}", st.signals);
}

/// The DC spike is inside a 4 MHz channel recorded with the default offset.
#[test]
fn decodes_a_channel_over_the_dc_spike() {
    let s = HackRfSettings {
        bandwidth_mhz: 4.0,
        ..HackRfSettings::default()
    };
    let ch = dvbt(4.0, 1.0, "OVERDC");
    let r = Radio {
        rate: 64e6 / 7.0,
        dc: 20.0,
        ..Radio::default()
    };
    let iq = capture(r, &[part(&ch, -1.75e6, 15.0)], 1.0);
    let (ts, st, _) = receive(&iq, s);
    assert_eq!((st.bandwidth_mhz, st.bad_packets), (4.0, 0), "{st:?}");
    assert!(has(&ts, b"OVERDC"));
}

/// The measurement behind `lock_timeout`: samples at the native rate until lock.
#[test]
#[ignore = "a measurement; run by hand with --release --nocapture"]
fn measure_time_to_lock() {
    use datv_dvbt::params::{MODE_2K, MODE_8K};
    use datv_hackrf::auto::lock_timeout;
    for (name, ch) in [
        ("DVB-T 2K", common::dvbt_mode(2.0, 4.0, "T", MODE_2K)),
        ("DVB-T 8K", common::dvbt_mode(2.0, 4.0, "T", MODE_8K)),
        ("DVB-T2 2K", dvbt2(2.0, 4.0)),
    ] {
        for from in [0usize, 100_000, 233_333, 377_777] {
            let mut t = datv_dvbt::DvbtReceiver::new(2.0);
            let mut t2 = datv_dvbt2::Dvbt2Receiver::new(2.0);
            let locked = ch.iq[from..].chunks(4096).position(|x| {
                t.feed(x);
                t2.feed(x);
                let st = t.status();
                st.state == 2 && st.detect >= 3 || t2.status().ts_flowing()
            });
            println!(
                "{name}: {:?} samples; the timeout is {} at 2 MHz, {} at 62.5 kHz",
                locked.map(|n| (n + 1) * 4096),
                lock_timeout(2.0),
                lock_timeout(0.0625)
            );
        }
    }
}

#[test]
fn nothing_there_is_not_an_error() {
    let iq = capture(radio(64e6 / 7.0), &[], 1.0);
    let (ts, st, seen) = receive(&iq, HackRfSettings::default());
    assert!(ts.is_empty() && seen.is_empty() && st.signals.is_empty());
    assert_eq!(st.standard, "searching");
    assert!((st.frequency_mhz - 435.25).abs() < 1e-9 && !st.running && st.error.is_empty());
}
