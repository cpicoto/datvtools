// SPDX-License-Identifier: GPL-3.0-or-later
//! A narrow DVB-T channel (333 kHz, one of the tezuka firmware's narrow widths) in a
//! synthetic HackRF capture at the receiver's own default rate (9.14 Msps, tuned 1.75 MHz above
//! the channel), decoded through the whole HackRF receiver chain.

use std::io::Write;
use std::sync::{Arc, Mutex};

use datv_dvbt::frontend::kaiser_lowpass;
use datv_dvbt::gen::{test_ts_source, Generator};
use datv_dvbt::params::*;
use datv_dvbt::Complex32 as C32;
use datv_hackrf::{HackRfDvbt, HackRfSettings, IqFormat, Source};

/// The signal sits `cfo_hz` above the channel centre.
fn capture(path: &std::path::Path, bw: f64, d: usize, symbols: usize, offset_hz: f64, cfo_hz: f64) {
    let p = Params {
        mode: MODE_2K,
        guard: GI_4,
        modulation: QPSK,
        cr_hp: R12,
        cr_lp: R12,
        ..Params::default()
    };
    let mut gen = Generator::new(p, test_ts_source(1, 0x0101, "NOCALLSIGN"));
    let fs = native_rate_hz(bw) * d as f64;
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
    let w = -2.0 * std::f64::consts::PI * (offset_hz - cfo_hz) / fs;
    let (mut rot, step) = (
        datv_dvbt::Complex32::new(1.0, 0.0),
        C32::new(w.cos() as f32, w.sin() as f32),
    );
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
        let v = acc * rot * 30.0 + C32::new(4.0, -3.0);
        rot *= step;
        if i % 1024 == 0 {
            rot /= rot.norm();
        }
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let n = ((seed >> 24) as f32 - 128.0) / 64.0;
        let q = |x: f32| (x + n).round().clamp(-127.0, 127.0) as i8 as u8;
        out.write_all(&[q(v.re), q(v.im)]).expect("write");
    }
}

#[test]
fn decodes_a_333_khz_channel_at_the_default_rate() {
    let settings = HackRfSettings {
        bandwidth_mhz: 0.333,
        ..HackRfSettings::default()
    };
    let d = settings.decimation();
    assert_eq!(d, 24);
    let dir = tempfile::tempdir().expect("tmp");
    let path = dir.path().join("cap.cs8");
    // 1.5 kHz off: a few ppm between two radios at 435 MHz, 8 carriers of this channel
    capture(&path, 0.333, d, 400, 1.75e6, 1_500.0);
    let got = Arc::new(Mutex::new(Vec::<u8>::new()));
    let g2 = got.clone();
    let rx = HackRfDvbt::start(
        settings,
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
    for _ in 0..1200 {
        if rx.finished() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(rx.finished(), "the decode did not finish in 60 s");
    let st = rx.status();
    rx.stop();
    let ts = got.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let n = ts.len() / 188;
    assert!(n > 80, "{n} packets, {st:?}");
    assert_eq!(st.standard, "DVB-T");
    assert!(st.tps.contains("QPSK"), "{}", st.tps);
    assert!((st.cfo_hz - 1_500.0).abs() < 100.0, "{}", st.cfo_hz);
    let bad = ts.chunks_exact(188).filter(|p| p[1] & 0x80 != 0).count();
    assert_eq!(bad, 0);
    assert!(ts
        .chunks_exact(188)
        .any(|p| p.windows(10).any(|w| w == b"NOCALLSIGN")));
}
