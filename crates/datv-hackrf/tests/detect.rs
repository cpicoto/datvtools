// SPDX-License-Identifier: GPL-3.0-or-later
//! Signals found in synthetic radio input: every bandwidth, and what must not be
//! taken for a signal.

mod common;

use common::{capture, dvbt, dvbt2, Channel, Part, Radio};
use datv_dvbt::params::NARROW_MHZ;
use datv_hackrf::auto::{scan_settings, settings_for};
use datv_hackrf::detect::{occupied_hz, BANDWIDTHS_MHZ};
use datv_hackrf::{HackRfSettings, Signal, SignalFinder, Standard};

const CENTER_MHZ: f64 = 1266.75;

fn rate_of(s: &HackRfSettings) -> f64 {
    let t = s.tune().expect("tune");
    f64::from(t.rate_hz) / f64::from(t.rate_div)
}

/// The rate the radio scans at: 18.29 Msps.
fn scan_rate() -> f64 {
    rate_of(&scan_settings(&HackRfSettings::default()))
}

/// The results of every period of `iq`.
fn find(iq: &[i8], rate: f64, usable_mhz: f64) -> Vec<Vec<Signal>> {
    let mut f = SignalFinder::new(rate, CENTER_MHZ, usable_mhz);
    let period = 2 * f.period();
    iq.chunks(period).filter_map(|p| f.feed_i8(p)).collect()
}

fn part(channel: &Channel, offset_hz: f64, snr_db: f64) -> Part<'_> {
    Part {
        channel,
        offset_hz,
        snr_db,
        at: 0.0,
    }
}

fn all_bandwidths() -> Vec<f64> {
    NARROW_MHZ.iter().chain(&BANDWIDTHS_MHZ).copied().collect()
}

/// Every bandwidth is the first candidate for its own signals, where it is, at the rate the
/// radio scans at, also one 1.8 MHz off the frequency asked for.
#[test]
fn every_bandwidth_is_recognised() {
    let rate = scan_rate();
    for bw in all_bandwidths() {
        let ch = if bw == 1.7 {
            dvbt2(bw, 0.51)
        } else {
            dvbt(bw, 0.51, "TEST")
        };
        // the widest just fits beside the radio's tuning
        let offset = -1.75e6 - 12_345.0;
        let radio = Radio {
            rate,
            dc: 3.0,
            seed: 7,
            ..Radio::default()
        };
        let results = find(
            &capture(radio, &[part(&ch, offset, 12.0)], 0.51),
            rate,
            14.0,
        );
        assert_eq!(results.len(), 2);
        for r in results {
            let [s] = r.as_slice() else {
                panic!("{bw} MHz: {r:?}");
            };
            assert_eq!(s.candidates[0].bandwidth_mhz, bw, "{s:?}");
            let want: &[Standard] = if bw == 1.7 {
                &[Standard::DvbT2]
            } else {
                &[Standard::DvbT, Standard::DvbT2]
            };
            assert_eq!(s.candidates[0].standards, want);
            let off = (s.centre_mhz - CENTER_MHZ) * 1e6 - offset;
            // a 62.5 kHz channel locks within about 5 kHz; 8 MHz has a carrier every 4.5 kHz,
            // and a weak one must not pass for the edge
            assert!(off.abs() < 700.0, "{bw} MHz: {off} Hz off");
            assert!((s.occupied_mhz * 1e6 / occupied_hz(bw) - 1.0).abs() < 0.035);
            // (the first DVB-T symbols of a stream are weaker than the rest)
            assert!((s.level_db - 12.3).abs() < 2.5, "{s:?}");
        }
    }
}

/// The narrow channels as DVB-T2, at the rate a recording of them has.
#[test]
fn narrow_dvbt2_is_recognised_in_a_recording() {
    for bw in NARROW_MHZ {
        let rate = rate_of(&settings_for(&HackRfSettings::default(), 1265.0, bw));
        let ch = dvbt2(bw, 0.26);
        let radio = Radio {
            rate,
            ..Radio::default()
        };
        let results = find(
            &capture(radio, &[part(&ch, -1.75e6, 15.0)], 0.26),
            rate,
            5.0,
        );
        let [s] = results[0].as_slice() else {
            panic!("{bw} MHz: {results:?}");
        };
        assert_eq!(s.candidates[0].bandwidth_mhz, bw, "{s:?}");
        assert!((s.centre_mhz - 1265.0).abs() < 0.02 * bw, "{s:?}");
    }
}

/// Noise, the DC spike and bare carriers are not signals, however strong.
#[test]
fn noise_dc_and_carriers_are_not_signals() {
    for rate in [64e6 / 7.0, scan_rate()] {
        for seed in 0..4 {
            let radio = Radio {
                rate,
                dc: if seed % 2 == 1 { 30.0 } else { 0.0 },
                carriers: if seed >= 2 {
                    &[(-1.75e6, 40.0), (0.9e6, 0.4), (0.92e6, 0.4), (2.1e6, 10.0)]
                } else {
                    &[]
                },
                imbalance: 0.05,
                seed,
            };
            for r in find(&capture(radio, &[], 0.8), rate, 6.0) {
                assert!(r.is_empty(), "seed {seed}: {r:?}");
            }
        }
    }
}

/// The image of a strong channel is not a signal; a second channel at the same place is.
#[test]
fn an_image_is_not_a_signal() {
    let rate = 64e6 / 7.0;
    for bw in [0.125, 2.0] {
        let ch = dvbt(bw, 0.26, "STRONG");
        let radio = Radio {
            rate,
            imbalance: 0.1, // an image 26 dB down
            ..Radio::default()
        };
        let strong = part(&ch, -1.75e6, if bw < 1.0 { 40.0 } else { 34.0 });
        let r = find(&capture(radio, &[strong], 0.26), rate, 6.0);
        assert_eq!(r[0].len(), 1, "{r:?}");
        assert!(r[0][0].centre_mhz < CENTER_MHZ, "{r:?}");

        let other = dvbt(bw, 0.27, "OTHER");
        let both = [part(&ch, -1.75e6, 24.0), part(&other, 1.75e6, 16.0)];
        let r = find(&capture(radio, &both, 0.26), rate, 6.0);
        assert_eq!(r[0].len(), 2, "{r:?}");
        assert!(r[0][0].centre_mhz < CENTER_MHZ, "strongest first: {r:?}");
        assert!(r[0].iter().all(|s| s.candidates[0].bandwidth_mhz == bw));
    }
}

/// Neighbours at the closest channel spacing stay two signals, 10 dB apart.
#[test]
fn neighbouring_channels_are_told_apart() {
    let rate = scan_rate();
    let a = dvbt(2.0, 0.26, "A");
    let b = dvbt(2.0, 0.27, "B");
    let parts = [part(&a, 1.5e6, 22.0), part(&b, 3.5e6, 12.0)];
    let radio = Radio {
        rate,
        ..Radio::default()
    };
    let r = find(&capture(radio, &parts, 0.26), rate, 14.0);
    assert_eq!(r[0].len(), 2, "{r:?}");
    for (s, want) in r[0].iter().zip([1.5, 3.5]) {
        assert!((s.centre_mhz - CENTER_MHZ - want).abs() < 0.02, "{s:?}");
        assert_eq!(s.candidates[0].bandwidth_mhz, 2.0);
    }
}

/// The measurement behind the limits in docs/CLI.md: how far over the noise a signal must be to
/// be found in each of 8 periods, and how far off its centre is then.
#[test]
#[ignore = "a measurement; run by hand with --release --nocapture"]
fn measure_detection_limits() {
    println!("bw_mhz  std  snr_db  found/8  first/8  centre_err_max_hz  (% of width)  level_db");
    for rate in [64e6 / 7.0, scan_rate()] {
        println!("rate {:.3} Msps", rate / 1e6);
        for bw in all_bandwidths() {
            if (rate < 1e7) != (bw <= 2.0) {
                continue;
            }
            for t2 in [false, true] {
                if bw == 1.7 && !t2 {
                    continue;
                }
                let secs = 2.01;
                let ch = if t2 {
                    dvbt2(bw, secs)
                } else {
                    dvbt(bw, secs, "T")
                };
                for snr in [-2.0, -1.0, 0.0, 1.0, 3.0, 10.0, 25.0] {
                    let radio = Radio {
                        rate,
                        dc: 3.0,
                        seed: 11 + snr as u64,
                        ..Radio::default()
                    };
                    let iq = capture(radio, &[part(&ch, -1.755e6, snr)], secs);
                    let usable = if rate < 1e7 { 6.0 } else { 14.0 };
                    let r = find(&iq, rate, usable);
                    let one: Vec<&Signal> =
                        r.iter().filter(|r| r.len() == 1).map(|r| &r[0]).collect();
                    let first = one
                        .iter()
                        .filter(|s| s.candidates[0].bandwidth_mhz == bw)
                        .count();
                    let err = one
                        .iter()
                        .map(|s| ((s.centre_mhz - CENTER_MHZ) * 1e6 + 1.755e6).abs())
                        .fold(0.0, f64::max);
                    println!(
                        "{bw:6}  {}  {snr:5}  {:3}  {first:3}  {err:8.0}  {:5.2}  {:.1}",
                        if t2 { "t2" } else { "t " },
                        one.len(),
                        err / bw / 1e4,
                        one.first().map_or(0.0, |s| s.level_db),
                    );
                }
            }
        }
    }
}
