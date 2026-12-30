// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! The whole receiver on a simulated Pluto+: synthetic channels, sent over the protocol of its
//! I/Q daemon at whatever rate and tuning the receiver asked for.

#[path = "common/fake_iiod.rs"]
mod fake_iiod;
#[path = "../../datv-hackrf/tests/common/mod.rs"]
mod synth;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use datv_hackrf::atv::gen::{at_rate, TestSignal};
use datv_hackrf::atv::{AtvMode, System};
use datv_hackrf::AtvOptions;
use datv_pluto::device::{Pluto, Running, Tune};
use datv_pluto::receiver::Source;
use datv_pluto::{PlutoError, PlutoReceiver, PlutoSettings, PlutoStatus};
use fake_iiod::{FakePluto, ADC_RATE, FIR, GAIN, MODE, OVERFLOW, RATE, TUNING, TX_GAIN, TX_OFF};

const FREQ_HZ: f64 = 1265e6;

/// A radio that hears `channel` on 1265 MHz, 15 dB over the noise.
fn hears(channel: synth::Channel, seconds: f64) -> FakePluto {
    FakePluto::start(Box::new(move |rate, tuning| {
        let radio = synth::Radio {
            rate,
            dc: 1.0,
            ..synth::Radio::default()
        };
        let part = synth::Part {
            channel: &channel,
            offset_hz: FREQ_HZ - tuning + 2e3,
            snr_db: 15.0,
            at: 0.0,
        };
        let iq = synth::capture(radio, &[part], seconds);
        // to 12 bits
        iq.into_iter().map(|v| i16::from(v) * 16).collect()
    }))
}

fn silence() -> FakePluto {
    hears(synth::dvbt(1.0, 0.1, "X"), 0.1)
}

fn at(radio: &FakePluto, bandwidth_mhz: f64) -> PlutoSettings {
    PlutoSettings {
        frequency_mhz: FREQ_HZ / 1e6,
        bandwidth_mhz,
        host: radio.host(),
        ..PlutoSettings::default()
    }
}

type Ts = Arc<Mutex<Vec<u8>>>;

fn start(s: &PlutoSettings, auto: bool) -> (Result<PlutoReceiver, PlutoError>, Ts) {
    let ts = Ts::default();
    let t2 = ts.clone();
    let sink: datv_hackrf::TsSink = Box::new(move |p| t2.lock().expect("lock").extend(p));
    let r = if auto {
        PlutoReceiver::start_auto(s, Source::Radio, sink)
    } else {
        PlutoReceiver::start(s, Source::Radio, None, sink)
    };
    (r, ts)
}

/// Waits until the status is as wanted.
fn wait(r: &PlutoReceiver, wanted: impl Fn(&PlutoStatus) -> bool) -> PlutoStatus {
    let t0 = Instant::now();
    loop {
        let s = r.status();
        if wanted(&s) {
            return s;
        }
        assert!(t0.elapsed() < Duration::from_secs(60), "{s:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn refusal(s: &PlutoSettings, auto: bool) -> String {
    let (r, _) = start(s, auto);
    r.err().expect("refused").to_string()
}

#[test]
fn receives_and_puts_the_settings_back() {
    let radio = hears(synth::dvbt(2.0, 1.6, "SERVICE"), 1.6);
    let before = radio.state.lock().expect("lock").values.clone();
    let (r, ts) = start(&at(&radio, 2.0), false);
    let r = r.expect("start");
    let s = wait(&r, |s| s.ts_locked && s.ok_packets > 30);
    assert_eq!((s.standard.as_str(), s.bandwidth_mhz), ("DVB-T", 2.0));
    assert_eq!(s.hardware.model, "Pluto+ (Z7010-AD9361)");
    assert_eq!(
        (s.hardware.gain_db, s.hardware.gain_auto),
        (Some(71.0), true)
    );
    assert!((s.hardware.cfo_hz - 2e3).abs() < 200.0, "{s:?}");
    assert_eq!(s.hardware.dropped_transfers, 0);
    assert_eq!(
        (radio.value(RATE).as_str(), radio.value(TUNING).as_str()),
        ("4571428", "1265000000")
    );
    assert_eq!(radio.value(ADC_RATE), radio.value(RATE));
    assert_eq!(r.finish(), Ok(()));
    let ts = ts.lock().expect("lock");
    assert!(ts.windows(7).any(|w| w == b"SERVICE"));
    let st = radio.state.lock().expect("lock");
    // the simulated radio rounds every rate down by 1 Hz
    for (k, v) in &before {
        let same = st.values[k] == *v || (v == "6857143" && st.values[k] == "6857142");
        assert!(same, "{k}: {v} is now {}", st.values[k]);
    }
    assert_eq!(st.open, 0);
    // nothing of the transmitter was written: altvoltage0 is the receiver's oscillator
    for (k, _) in &st.written {
        assert!(!k.contains("OUTPUT") || k.contains("altvoltage0"), "{k}");
    }
}

#[test]
fn finds_the_bandwidth() {
    for (channel, bw, standard) in [
        (synth::dvbt2(0.333, 3.0), 0.333, "DVB-T2"),
        (synth::dvbt(6.0, 1.0, "WIDE"), 6.0, "DVB-T"),
    ] {
        let radio = hears(channel, if bw < 1.0 { 3.0 } else { 1.0 });
        let (r, _) = start(&at(&radio, 2.0), true);
        let r = r.expect("start");
        assert_eq!(radio.value(RATE), "13714285");
        let s = wait(&r, |s| s.ts_locked && s.ok_packets > 10);
        assert_eq!((s.standard.as_str(), s.bandwidth_mhz), (standard, bw));
        assert_ne!(radio.value(RATE), "13714285");
        assert_eq!(r.finish(), Ok(()));
    }
}

#[test]
fn fixed_gain() {
    let radio = silence();
    radio.set(FIR, "1");
    let s = PlutoSettings {
        gain_db: Some(40.0),
        ..at(&radio, 1.0)
    };
    let (r, _) = start(&s, false);
    let r = r.expect("start");
    assert_eq!(
        (radio.value(MODE).as_str(), radio.value(FIR).as_str()),
        ("manual", "0")
    );
    let h = r.status().hardware;
    assert_eq!((h.gain_db, h.gain_auto), (Some(40.0), false));
    drop(r);
    assert_eq!(
        (radio.value(MODE).as_str(), radio.value(FIR).as_str()),
        ("slow_attack", "1")
    );
    assert_eq!(radio.value(GAIN), "71.000000 dB");
}

/// The transmitter shares the sample rate: it is not changed under a transmission.
#[test]
fn leaves_a_transmitting_radio_alone() {
    let radio = silence();
    radio.set(TX_OFF, "0");
    radio.set(TX_GAIN, "-10.000000 dB");
    for auto in [false, true] {
        let e = refusal(&at(&radio, 2.0), auto);
        assert!(e.contains("is transmitting"), "{e}");
    }
    assert_eq!(radio.state.lock().expect("lock").written, []);
    // the rate it has does for 6 MHz
    assert!(start(&at(&radio, 6.0), false).0.is_ok());
}

/// Without knowing whether it transmits, the rate is not changed either.
#[test]
fn an_unknown_transmitter_state_is_not_silence() {
    for unknown in [TX_OFF, TX_GAIN] {
        let radio = silence();
        radio.set(TX_OFF, "0");
        let mut st = radio.state.lock().expect("lock");
        st.values.remove(unknown);
        drop(st);
        refusal(&at(&radio, 2.0), false);
        assert_eq!(radio.state.lock().expect("lock").written, []);
    }
}

#[test]
fn a_manual_gain_is_put_back_after_the_automatic_one() {
    let radio = silence();
    radio.set(MODE, "manual");
    radio.set(GAIN, "40.000000 dB");
    let (r, _) = start(&at(&radio, 1.0), false);
    let r = r.expect("start");
    assert_eq!(radio.value(MODE), "slow_attack");
    radio.set(GAIN, "71.000000 dB");
    drop(r);
    assert_eq!(radio.value(MODE), "manual");
    assert_eq!(radio.value(GAIN), "40.000000 dB");
}

/// The samples after a gap are only handed on once it is counted.
#[test]
fn an_overflow_is_known_before_the_samples_after_it() {
    let radio = silence();
    let pluto = Pluto::open(&radio.host(), 1).expect("open");
    let tune = Tune {
        freq_hz: 1_265_000_000,
        rate_hz: 13_714_286,
        filter_hz: 10_000_000,
        gain_db: None,
    };
    let mut running = Running::start(pluto, &tune, false).expect("start");
    for n in 1..=5 {
        radio.state.lock().expect("lock").overflow = OVERFLOW;
        // the radio still sends the buffers it had
        for _ in 0..8 {
            while running.samples().expect("samples").is_none() {}
        }
        assert_eq!(running.lost(), n);
    }
}

#[test]
fn does_not_record_over_its_input() {
    let dir = tempfile::tempdir().expect("tmp");
    let path = dir.path().join("a.cs8");
    std::fs::write(&path, [1; 64]).expect("write");
    let source = Source::File {
        path: path.clone(),
        format: datv_hackrf::IqFormat::Cs8,
        realtime: false,
    };
    let s = PlutoSettings::default();
    let r = PlutoReceiver::start(&s, source, Some(path.clone()), Box::new(|_| {}));
    assert!(r.is_err());
    assert_eq!(std::fs::read(&path).expect("read"), [1; 64]);
}

/// Another program that takes the radio over keeps its settings.
#[test]
fn a_changed_rate_ends_the_reception() {
    let radio = silence();
    let (r, _) = start(&at(&radio, 1.0), false);
    let r = r.expect("start");
    radio.set(RATE, "6857143");
    wait(&r, |_| r.finished());
    let e = r.finish().expect_err("taken over");
    assert!(e.contains("another program changed the sample rate"), "{e}");
    assert_eq!(radio.value(TUNING), "1265000000");
}

#[test]
fn overflows_are_counted_and_cleared() {
    let radio = silence();
    let (r, _) = start(&at(&radio, 1.0), false);
    let r = r.expect("start");
    for n in 1..=2 {
        radio.state.lock().expect("lock").overflow = OVERFLOW;
        wait(&r, |s| s.hardware.dropped_transfers == n);
    }
    assert_eq!(radio.state.lock().expect("lock").overflow, 0);
}

#[test]
fn a_lost_connection_is_a_failure() {
    let radio = silence();
    let (r, _) = start(&at(&radio, 1.0), false);
    let r = r.expect("start");
    radio.state.lock().expect("lock").hang_up = true;
    wait(&r, |_| r.finished());
    let s = r.status();
    assert!(!s.running && s.error.contains("stopped sending"), "{s:?}");
    let e = r.finish().expect_err("lost");
    assert!(e.contains("stopped sending samples"), "{e}");
}

#[test]
fn one_program_at_a_time() {
    let radio = silence();
    let (first, _) = start(&at(&radio, 1.0), false);
    let first = first.expect("start");
    let before = radio.state.lock().expect("lock").written.len();
    // with other settings, which would disturb the first
    let e = refusal(&at(&radio, 6.0), false);
    assert!(e.contains("in use by another program"), "{e}");
    assert_eq!(radio.state.lock().expect("lock").written.len(), before);
    // and the first goes on
    assert!(!first.finished());
}

#[test]
fn no_radio_there() {
    // a port nobody listens on
    let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let host = l.local_addr().expect("address").to_string();
    drop(l);
    let s = PlutoSettings {
        host: host.clone(),
        ..PlutoSettings::default()
    };
    let e = refusal(&s, false);
    assert!(e.contains(&host) && !e.is_empty(), "{e}");
    assert_eq!(datv_pluto::probe(&host).expect("probe"), None);
    let radio = silence();
    let found = datv_pluto::probe(&radio.host())
        .expect("probe")
        .expect("found");
    assert_eq!(found.firmware, "tezuka-v0.3.24-dvbt.14");
}

/// Analogue television is found and received at the rates that suit it, and the scan goes on at
/// its own.
#[test]
fn finds_analogue_television() {
    let signal = TestSignal {
        sound: Some((4.5, 25.0)),
        deviation_mhz: 3.0,
        ..TestSignal::new(System::Ntsc)
    };
    // 30 pictures, so that they go on when it is played again
    let (fm, am) = (signal.fm(1.001), signal.am(1.001, true));
    for (x, standard, rate, tuning) in [
        (fm, "FM-ATV", "13714285", "1265000000"),
        (am, "AM-ATV", "9142856", "1267900000"),
    ] {
        let radio = FakePluto::start(Box::new(move |rate, tuning| {
            at_rate(&x, rate, tuning - FREQ_HZ)
                .into_iter()
                .flat_map(|v| [v.0, v.1])
                .map(|v| (v * 1800.0) as i16)
                .collect()
        }));
        let s = PlutoSettings {
            atv: Some(AtvOptions::default()),
            ..at(&radio, 2.0)
        };
        let (r, ts) = start(&s, true);
        let r = r.expect("start");
        let s = wait(&r, |s| s.ts_locked && s.ok_packets > 500);
        assert_eq!(s.standard, standard);
        let atv = s.hardware.atv.expect("analogue");
        assert!(atv.colour && !atv.inverted, "{atv:?}");
        assert_eq!(
            (radio.value(RATE).as_str(), radio.value(TUNING).as_str()),
            (rate, tuning)
        );
        assert_eq!(r.finish(), Ok(()));
        assert!(ts.lock().expect("lock").len() > 500 * 188);
    }
}

#[test]
fn analogue_settings() {
    let s = |mode, bandwidth_mhz, tuning_offset_khz| PlutoSettings {
        bandwidth_mhz,
        tuning_offset_khz,
        atv: Some(AtvOptions {
            mode: Some(mode),
            ..AtvOptions::default()
        }),
        ..PlutoSettings::default()
    };
    for (mode, bw, offset, rate) in [
        (AtvMode::Fm, 12.0, 0.0, 13_714_286.0),
        (AtvMode::Fm, 17.0, 0.0, 20e6),
        (AtvMode::Am, 8.0, 2900.0, 9_142_857.0),
        (AtvMode::Am, 8.0, 1000.0, 13_714_286.0),
    ] {
        let s = s(mode, bw, offset);
        assert!(s.check(false).is_ok() && s.check(true).is_ok());
        let c = s.capture_atv(mode).expect("fits");
        assert_eq!(c.rate_hz, rate, "{mode:?} {bw}");
        assert!(f64::from(c.filter_hz) <= 0.9 * rate);
    }
    assert!(s(AtvMode::Fm, 2.0, 0.0).check(false).is_err());
    assert!(s(AtvMode::Fm, 17.0, 1000.0).check(false).is_err());
    assert!(s(AtvMode::Am, 8.0, f64::NAN).check(false).is_err());
}
