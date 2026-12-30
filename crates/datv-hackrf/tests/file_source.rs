// SPDX-License-Identifier: GPL-3.0-or-later
//! A synthetic HackRF capture (cs8, 9.14 Msps, tuned 1.75 MHz above a 2 MHz DVB-T channel)
//! decoded through the whole HackRF receiver chain.

use std::io::Write;
use std::sync::{Arc, Mutex};

use datv_dvbt::frontend::kaiser_lowpass;
use datv_dvbt::gen::{test_ts_source, Generator};
use datv_dvbt::params::*;
use datv_dvbt::Complex32 as C32;
use datv_hackrf::{HackRfDvbt, HackRfSettings, IqFormat, Source};

fn capture(path: &std::path::Path, symbols: usize, offset_hz: f64) {
    let p = Params {
        mode: MODE_2K,
        guard: GI_4,
        modulation: QPSK,
        cr_hp: R12,
        cr_lp: R12,
        ..Params::default()
    };
    let mut gen = Generator::new(p, test_ts_source(1, 0x0101, "NOCALLSIGN"));
    let d = 4usize;
    let fs = native_rate_hz(2.0) * d as f64;
    let taps = kaiser_lowpass(0.42 / d as f64, 0.58 / d as f64, 70.0);
    let half = taps.len() / 2;
    let mut sym = Vec::new();
    let mut native = vec![C32::new(0.0, 0.0); 3000];
    for _ in 0..symbols {
        gen.next_symbol(&mut sym);
        native.extend_from_slice(&sym);
    }
    let mut out = std::io::BufWriter::new(std::fs::File::create(path).expect("create"));
    let mut seed = 1u32;
    for i in 0..native.len() * d {
        // polyphase interpolation by d
        let mut acc = C32::new(0.0, 0.0);
        let first = (i + d - 1).saturating_sub(half) / d;
        let last = ((i + half) / d).min(native.len() - 1);
        for (j, &v) in native.iter().enumerate().take(last + 1).skip(first) {
            let t = j * d + half;
            if t >= i && t - i < taps.len() {
                acc += v * taps[t - i] * d as f32;
            }
        }
        let a = -2.0 * std::f64::consts::PI * (offset_hz - 3_100.0) * i as f64 / fs;
        let v = acc * C32::new(a.cos() as f32, a.sin() as f32) * 30.0 + C32::new(4.0, -3.0);
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let n = ((seed >> 24) as f32 - 128.0) / 64.0;
        let q = |x: f32| (x + n).round().clamp(-127.0, 127.0) as i8 as u8;
        out.write_all(&[q(v.re), q(v.im)]).expect("write");
    }
}

/// FNV-1a, 64 bits: a fingerprint of the decoded transport stream for the golden-output checks.
fn fingerprint(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[test]
fn decodes_a_synthetic_hackrf_capture() {
    let dir = tempfile::tempdir().expect("tmp");
    let path = dir.path().join("cap.cs8");
    capture(&path, 700, 1.75e6);
    let t0 = std::time::Instant::now();
    let got = Arc::new(Mutex::new(Vec::<u8>::new()));
    let g2 = got.clone();
    let rx = HackRfDvbt::start(
        HackRfSettings::default(),
        Source::File {
            path,
            format: IqFormat::Cs8,
            realtime: false,
            repeat: false,
        },
        None,
        Box::new(move |p| {
            g2.lock()
                .unwrap_or_else(|e| e.into_inner())
                .extend_from_slice(p)
        }),
    )
    .expect("start");
    for _ in 0..600 {
        if rx.finished() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(rx.finished(), "the decode did not finish in 30 s");
    let st = rx.status();
    rx.stop();
    // 700 symbols of 2K GI 1/4 at 2 MHz = 0.784 s of signal
    eprintln!(
        "decoded 0.784 s of signal in {:.3} s",
        t0.elapsed().as_secs_f64()
    );
    let ts = got.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let n = ts.len() / 188;
    assert!(n > 400, "{n} packets, {st:?}");
    assert!(st.tps.contains("QPSK"), "{}", st.tps);
    assert!((st.cfo_hz - 3_100.0).abs() < 200.0, "{}", st.cfo_hz);
    // the SDT names the service
    let name_seen = ts
        .chunks_exact(188)
        .any(|p| p.windows(10).any(|w| w == b"NOCALLSIGN"));
    assert!(name_seen);
    let bad = ts.chunks_exact(188).filter(|p| p[1] & 0x80 != 0).count();
    assert_eq!(bad, 0);
    // Golden output: the same capture must decode to the same bytes. If a deliberate
    // change to the demodulator alters them, explain it in the pull request and update this.
    assert_eq!(
        (ts.len(), format!("{:016x}", fingerprint(&ts))),
        (91_368, "a8c0594eb2cd5384".to_owned()),
        "the decoded transport stream changed"
    );
}

/// Decodes `path` while recording to `record`; returns the TS and the last status.
fn decode_and_record(
    path: &std::path::Path,
    format: IqFormat,
    record: &std::path::Path,
) -> (Vec<u8>, datv_hackrf::HackRfStatus) {
    let got = Arc::new(Mutex::new(Vec::<u8>::new()));
    let g2 = got.clone();
    let rx = HackRfDvbt::start(
        HackRfSettings::default(),
        Source::File {
            path: path.to_owned(),
            format,
            realtime: false,
            repeat: false,
        },
        Some(record.to_owned()),
        Box::new(move |p| {
            g2.lock()
                .unwrap_or_else(|e| e.into_inner())
                .extend_from_slice(p)
        }),
    )
    .expect("start");
    for _ in 0..1200 {
        if rx.finished() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let st = rx.status();
    assert_eq!(rx.finish(), Ok(()));
    let ts = got.lock().unwrap_or_else(|e| e.into_inner()).clone();
    (ts, st)
}

/// A float recording gives the same TS, input level and cs8 recording as the cs8 original.
#[test]
fn cf32_input_records_cs8_and_reports_the_level() {
    let dir = tempfile::tempdir().expect("tmp");
    let cs8 = dir.path().join("cap.cs8");
    capture(&cs8, 300, 1.75e6);
    let samples = std::fs::read(&cs8).expect("read");
    let floats: Vec<u8> = samples
        .iter()
        .flat_map(|&b| (f32::from(b as i8) / 128.0).to_le_bytes())
        .collect();
    let cf32 = dir.path().join("cap.cf32");
    std::fs::write(&cf32, floats).expect("write");
    let (rec8, rec32) = (dir.path().join("a.cs8"), dir.path().join("b.cs8"));
    let (ts8, st8) = decode_and_record(&cs8, IqFormat::Cs8, &rec8);
    let (ts32, st32) = decode_and_record(&cf32, IqFormat::Cf32, &rec32);
    assert!(!ts8.is_empty() && ts8 == ts32);
    assert!(std::fs::read(&rec8).expect("read") == samples);
    assert!(std::fs::read(&rec32).expect("read") == samples);
    assert!(st8.input_dbfs < -3.0, "{}", st8.input_dbfs);
    // each is the level of the last status period, not of the same samples
    assert!(
        (st8.input_dbfs - st32.input_dbfs).abs() < 1.0,
        "{} and {}",
        st8.input_dbfs,
        st32.input_dbfs
    );
}

/// Recording over the input is refused before the input is touched.
#[test]
fn refuses_to_record_over_the_input() {
    let dir = tempfile::tempdir().expect("tmp");
    let path = dir.path().join("cap.cs8");
    std::fs::write(&path, [1u8; 1000]).expect("write");
    let r = HackRfDvbt::start(
        HackRfSettings::default(),
        Source::File {
            path: path.clone(),
            format: IqFormat::Cs8,
            realtime: false,
            repeat: false,
        },
        Some(path.clone()),
        Box::new(|_| {}),
    );
    assert!(r.is_err());
    assert_eq!(std::fs::read(&path).expect("read"), [1u8; 1000]);
}
