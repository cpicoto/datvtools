// SPDX-License-Identifier: GPL-3.0-or-later
//! Synthetic HackRF captures of DVB-T2 (cs8, tuned 1.75 MHz above the channel) decoded through
//! the whole HackRF receiver chain: 2 MHz with the standard found automatically, 1.7 MHz, and
//! every narrow channel.

use std::collections::HashSet;
use std::io::Write;
use std::sync::{Arc, Mutex};

use datv_dvbt2::frontend::Resampler;
use datv_dvbt2::gen::{default_cfg, Generator};
use datv_dvbt2::{native_rate_hz, Cfg, Complex32 as C32};
use datv_hackrf::{HackRfDvbt, HackRfSettings, IqFormat, Source, Standard};

fn test_ts(n: usize) -> Vec<u8> {
    let mut s = 5u32;
    let mut out = Vec::with_capacity(n * 188);
    for i in 0..n {
        out.extend_from_slice(&[0x47, 0x01, 0x00, 0x10 | (i as u8 & 15)]);
        for _ in 4..188 {
            s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            out.push((s >> 24) as u8);
        }
    }
    out
}

/// Writes the capture and returns the transport stream it carries.
fn capture(
    path: &std::path::Path,
    bw: f64,
    radio_rate: f64,
    frames: usize,
    cfo_hz: f64,
) -> Vec<u8> {
    let cfg = default_cfg(1, 2, 2, 30);
    capture_cfg(path, &cfg, native_rate_hz(bw), radio_rate, frames, cfo_hz)
}

/// The same for any configuration and native rate.
fn capture_cfg(
    path: &std::path::Path,
    cfg: &Cfg,
    native: f64,
    radio_rate: f64,
    frames: usize,
    cfo_hz: f64,
) -> Vec<u8> {
    let mut g = Generator::new(cfg).expect("generator");
    let fb = g.frame_bytes();
    let ts = test_ts(fb * frames / 188 + 2);
    let mut x = vec![C32::new(0.0, 0.0); 5000];
    for f in 0..frames {
        x.extend(g.frame_iq(&ts[f * fb..(f + 1) * fb]));
    }
    x.extend(vec![C32::new(0.0, 0.0); 20000]);
    let mut up = Vec::new();
    Resampler::new(native, radio_rate, native * 0.45).process(&x, &mut up);
    let offset = 1.75e6;
    let mut out = std::io::BufWriter::new(std::fs::File::create(path).expect("create"));
    let mut seed = 1u32;
    for (i, v) in up.iter().enumerate() {
        let a = -std::f64::consts::TAU * ((offset - cfo_hz) * i as f64 / radio_rate).fract();
        let v = v * C32::from_polar(1.0, a as f32) * 30.0 + C32::new(4.0, -3.0);
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let n = ((seed >> 24) as f32 - 128.0) / 64.0;
        let q = |x: f32| (x + n).round().clamp(-127.0, 127.0) as i8 as u8;
        out.write_all(&[q(v.re), q(v.im)]).expect("write");
    }
    ts
}

/// FNV-1a, 64 bits: a fingerprint of the decoded transport stream for the golden-output checks.
fn fingerprint(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn decode(
    path: std::path::PathBuf,
    settings: HackRfSettings,
) -> (Vec<u8>, datv_hackrf::HackRfStatus) {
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
    (ts, st)
}

fn check(sent: &[u8], got: &[u8], st: &datv_hackrf::HackRfStatus, cfo_hz: f64) {
    let input: HashSet<&[u8]> = sent.chunks(188).collect();
    let n = got.len() / 188;
    assert!(n > 500, "{n} packets, {st:?}");
    assert!(
        got.chunks(188).all(|p| input.contains(p)),
        "packets that were not sent"
    );
    assert_eq!(st.standard, "DVB-T2", "{st:?}");
    assert!(st.tps.starts_with("DVB-T2 2K 16-QAM 2/3"), "{}", st.tps);
    assert!((st.cfo_hz - cfo_hz).abs() < 200.0, "{}", st.cfo_hz);
    assert_eq!(st.bad_packets, 0, "{st:?}");
}

#[test]
fn decodes_dvbt2_found_automatically() {
    let dir = tempfile::tempdir().expect("tmp");
    let path = dir.path().join("t2.cs8");
    let sent = capture(&path, 2.0, 4.0 * 16e6 / 7.0, 8, 2_300.0);
    let (got, st) = decode(path, HackRfSettings::default());
    check(&sent, &got, &st, 2_300.0);
    // Golden output: the same capture must decode to the same bytes. If a deliberate
    // change to the demodulator alters them, explain it in the pull request and update this.
    assert_eq!(
        (got.len(), format!("{:016x}", fingerprint(&got))),
        (126_524, "5a2cd975532a28ac".to_owned()),
        "the decoded transport stream changed"
    );
}

/// Every narrow channel at the receiver's own rates, with the frames the
/// tezuka firmware makes there: QPSK 1/2, GI 1/32, PP4, 24 data symbols.
#[test]
fn decodes_narrow_dvbt2_found_automatically() {
    for (bw, exact, cfo_hz) in [
        (0.0625, 0.0625, 1_900.0),
        (0.125, 0.125, -3_000.0),
        (0.25, 0.25, 3_000.0),
        (0.333, 1.0 / 3.0, -4_000.0),
        (0.5, 0.5, 4_000.0),
        (0.667, 2.0 / 3.0, -6_000.0),
    ] {
        let settings = HackRfSettings {
            bandwidth_mhz: bw,
            ..HackRfSettings::default()
        };
        let mut cfg = default_cfg(0, 0, 0, 24);
        cfg.pp = 4;
        cfg.l1_mod = 0;
        cfg.t2_version = 0;
        cfg.fec_blocks = 5;
        let native = native_rate_hz(exact);
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("narrow.cs8");
        let radio_rate = native * settings.decimation() as f64;
        let sent = capture_cfg(&path, &cfg, native, radio_rate, 3, cfo_hz);
        let (got, st) = decode(path, settings);
        let input: HashSet<&[u8]> = sent.chunks(188).collect();
        assert!(got.len() / 188 >= 60, "{bw}: {st:?}");
        assert!(got.chunks(188).all(|p| input.contains(p)), "{bw}");
        assert_eq!(st.standard, "DVB-T2", "{bw}: {st:?}");
        assert!(st.tps.starts_with("DVB-T2 2K QPSK 1/2"), "{}", st.tps);
        assert!((st.cfo_hz - cfo_hz).abs() < 20.0, "{bw}: {}", st.cfo_hz);
        assert_eq!(st.bad_packets, 0, "{bw}: {st:?}");
    }
}

#[test]
fn decodes_dvbt2_at_1_7_mhz() {
    let dir = tempfile::tempdir().expect("tmp");
    let path = dir.path().join("t2_17.cs8");
    let sent = capture(&path, 1.7, 8e6, 8, -1_200.0);
    let settings = HackRfSettings {
        bandwidth_mhz: 1.7,
        standard: Standard::DvbT2,
        ..HackRfSettings::default()
    };
    assert_eq!(
        settings.tune().map(|t| (t.rate_hz, t.rate_div)),
        Ok((8_000_000, 1))
    );
    let (got, st) = decode(path, settings);
    check(&sent, &got, &st, -1_200.0);
    assert_eq!(
        (got.len(), format!("{:016x}", fingerprint(&got))),
        (126_524, "5a2cd975532a28ac".to_owned()),
        "the decoded transport stream changed"
    );
}
