// SPDX-License-Identifier: GPL-3.0-or-later
//! End-to-end: generator -> impairments -> (front end) -> receiver -> the same transport stream.

use datv_dvbt::frontend::FrontEnd;
use datv_dvbt::gen::{test_ts_source, Generator};
use datv_dvbt::params::*;
use datv_dvbt::DvbtReceiver;
use rustfft::num_complex::Complex32 as C32;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn gauss(&mut self) -> f64 {
        let u1 = self.next().max(1e-12);
        let u2 = self.next();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }
}

/// Reference packets: the generator's own source, run again.
fn reference(n: usize) -> Vec<[u8; 188]> {
    let mut src = test_ts_source(5, 0x1234, "W7TEST");
    (0..n)
        .map(|_| {
            let mut p = [0u8; 188];
            src(&mut p);
            p
        })
        .collect()
}

/// Checks the received packets are a run of consecutive reference packets; returns how many are
/// error-free.
fn check(rx: &[u8], refs: &[[u8; 188]]) -> usize {
    assert!(rx.len() >= 188 * 20, "only {} packets", rx.len() / 188);
    let pk: Vec<&[u8]> = rx.chunks_exact(188).collect();
    // find the first clean packet that is unique in the reference (a private-data packet)
    let (i0, start) = pk
        .iter()
        .enumerate()
        .filter(|(_, p)| p[1] & 0x80 == 0 && p[1] == 0x01)
        .find_map(|(i, p)| refs.iter().position(|r| &r[..] == *p).map(|j| (i, j)))
        .expect("a private packet of the reference");
    let mut good = 0;
    for (i, p) in pk.iter().enumerate().skip(i0) {
        let j = start + (i - i0);
        if j >= refs.len() {
            break;
        }
        if p[1] & 0x80 == 0 {
            assert_eq!(*p, &refs[j][..], "packet {i} differs");
            good += 1;
        }
    }
    good
}

#[allow(clippy::too_many_arguments)]
fn run(
    p: Params,
    symbols: usize,
    cfo_hz: f64,
    snr_db: f64,
    delay: usize,
    mirror: bool,
    clock_ppm: f64,
    frontend: Option<(usize, f64)>,
) -> (usize, datv_dvbt::RxStatus) {
    run_bw(
        2.0, p, symbols, cfo_hz, snr_db, delay, mirror, clock_ppm, frontend,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_bw(
    bw: f64,
    p: Params,
    symbols: usize,
    cfo_hz: f64,
    snr_db: f64,
    delay: usize,
    mirror: bool,
    clock_ppm: f64,
    frontend: Option<(usize, f64)>,
) -> (usize, datv_dvbt::RxStatus) {
    let fs = native_rate_hz(bw);
    let mut gen = Generator::new(p, test_ts_source(5, 0x1234, "W7TEST"));
    let mut sig = vec![C32::new(0.0, 0.0); delay];
    let mut s = Vec::new();
    for _ in 0..symbols {
        gen.next_symbol(&mut s);
        sig.extend_from_slice(&s);
    }
    // sample clock offset: windowed-sinc interpolation at a slightly different rate
    if clock_ppm != 0.0 {
        let r = 1.0 + clock_ppm * 1e-6;
        let n = ((sig.len() - 80) as f64 / r) as usize;
        sig = (0..n)
            .map(|i| {
                let t = 40.0 + i as f64 * r;
                let k = t as i64;
                let mut acc = C32::new(0.0, 0.0);
                for j in k - 31..=k + 32 {
                    let x = t - j as f64;
                    let sinc = if x.abs() < 1e-9 {
                        1.0
                    } else {
                        (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
                    };
                    let w = 0.5 + 0.5 * (std::f64::consts::PI * x / 33.0).cos();
                    acc += sig[j as usize] * (sinc * w) as f32;
                }
                acc
            })
            .collect();
    }
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let sigma = (10f64.powf(-snr_db / 10.0) / 2.0).sqrt();
    let mut rx = DvbtReceiver::new(bw);
    let mut out = Vec::new();
    match frontend {
        None => {
            for (i, v) in sig.iter_mut().enumerate() {
                let a = 2.0 * std::f64::consts::PI * cfo_hz * i as f64 / fs;
                let mut z = *v * C32::new(a.cos() as f32, a.sin() as f32);
                if mirror {
                    z = z.conj();
                }
                *v = z + C32::new((sigma * rng.gauss()) as f32, (sigma * rng.gauss()) as f32);
            }
            for chunk in sig.chunks(10_000) {
                rx.feed(chunk);
                rx.take_packets(&mut out);
            }
        }
        Some((d, offset)) => {
            // upsample by d (zero-stuff + the front end's own filter would be circular): use
            // sample-and-hold then the channel moved to -offset, plus a DC spike
            let fe_rate = fs * d as f64;
            let mut up = Vec::with_capacity(sig.len() * d);
            let mut fe = FrontEnd::new(bw, d, offset);
            // a simple interpolator: FIR lowpass via the front end's own design
            let taps = datv_dvbt::frontend::kaiser_lowpass(0.42 / d as f64, 0.58 / d as f64, 70.0);
            let mut z = vec![C32::new(0.0, 0.0); sig.len() * d];
            for (i, v) in sig.iter().enumerate() {
                z[i * d] = *v * d as f32;
            }
            let half = taps.len() / 2;
            for i in 0..z.len() {
                let mut acc = C32::new(0.0, 0.0);
                for (t, &h) in taps.iter().enumerate() {
                    let j = i as i64 + t as i64 - half as i64;
                    if j >= 0 && (j as usize) < z.len() && (j as usize).is_multiple_of(d) {
                        acc += z[j as usize] * h;
                    }
                }
                let a = 2.0 * std::f64::consts::PI * (cfo_hz - offset) * i as f64 / fe_rate;
                let mut w = acc * C32::new(a.cos() as f32, a.sin() as f32) + C32::new(0.05, -0.03);
                w += C32::new((sigma * rng.gauss()) as f32, (sigma * rng.gauss()) as f32);
                up.push(w);
            }
            // through the 8-bit path, like the HackRF
            let iq: Vec<i8> = up
                .iter()
                .flat_map(|v| {
                    [
                        (v.re * 40.0).round().clamp(-127.0, 127.0) as i8,
                        (v.im * 40.0).round().clamp(-127.0, 127.0) as i8,
                    ]
                })
                .collect();
            let mut nat = Vec::new();
            for chunk in iq.chunks(65_536) {
                nat.clear();
                fe.process_i8(chunk, &mut nat);
                rx.feed(&nat);
                rx.take_packets(&mut out);
            }
        }
    }
    let st = rx.status();
    let refs = reference(symbols * 40 + 1000);
    (check(&out, &refs), st)
}

fn qpsk12() -> Params {
    Params {
        mode: MODE_2K,
        guard: GI_4,
        modulation: QPSK,
        cr_hp: R12,
        cr_lp: R12,
        ..Params::default()
    }
}

#[test]
fn clean_2k_qpsk_half() {
    let (good, st) = run(qpsk12(), 600, 0.0, 40.0, 1234, false, 0.0, None);
    assert_eq!(st.params.map(|p| p.modulation), Some(QPSK));
    assert!(good > 350, "{good} good packets, {st:?}");
    assert_eq!(st.fec.rs_failed, 0);
}

#[test]
fn reports_the_cell_id() {
    let p = Params {
        cell_id: 0xBEEF,
        cell_id_length: true,
        ..qpsk12()
    };
    let (_, st) = run(p, 600, 0.0, 40.0, 1234, false, 0.0, None);
    assert_eq!(st.params.map(|p| p.cell_id), Some(0xBEEF));
    // a transmission without one
    let (_, st) = run(qpsk12(), 600, 0.0, 40.0, 1234, false, 0.0, None);
    assert_eq!(
        st.params.map(|p| (p.cell_id, p.cell_id_length)),
        Some((0, false))
    );
}

#[test]
fn offset_noise_and_clock_2k_16qam() {
    let p = Params {
        modulation: QAM16,
        cr_hp: R23,
        guard: GI_8,
        ..qpsk12()
    };
    // 9 kHz off (8 carriers + a fraction), 20 dB SNR, 30 ppm clock error
    let (good, st) = run(p, 900, 9_150.0, 20.0, 777, false, 30.0, None);
    assert!(good > 1000, "{good} good packets, {st:?}");
    assert!((st.cfo_hz - 9_150.0).abs() < 100.0, "{}", st.cfo_hz);
}

#[test]
fn mirrored_spectrum() {
    let (good, st) = run(qpsk12(), 700, -3_000.0, 30.0, 99, true, 0.0, None);
    assert!(st.mirrored);
    assert!(good > 300, "{good} good packets, {st:?}");
}

#[test]
fn through_the_hackrf_front_end() {
    // radio at 4 x 2.2857 Msps, tuned 1.75 MHz above the channel, 8-bit samples
    let (good, st) = run(
        qpsk12(),
        500,
        4_000.0,
        25.0,
        5000,
        false,
        0.0,
        Some((4, 1.75e6)),
    );
    assert!(good > 300, "{good} good packets, {st:?}");
}

#[test]
fn eight_k_64qam() {
    let p = Params {
        mode: MODE_8K,
        guard: GI_32,
        modulation: QAM64,
        cr_hp: R34,
        cr_lp: R34,
        ..Params::default()
    };
    let (good, st) = run(p, 900, -1_500.0, 32.0, 4321, false, 20.0, None);
    assert!(good > 2000, "{good} good packets, {st:?}");
}

/// Margin check at QPSK 7/8 (run with --ignored --nocapture): packet error rate vs SNR.
#[test]
#[ignore]
fn sweep_qpsk_78() {
    let p = Params {
        guard: GI_32,
        cr_hp: R78,
        cr_lp: R78,
        ..qpsk12()
    };
    for snr in [6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0, 14.0] {
        let (good, st) =
            std::panic::catch_unwind(|| run(p, 900, -760.0, snr, 321, false, 1.5, None))
                .unwrap_or((0, datv_dvbt::RxStatus::default()));
        let f = &st.fec;
        let tot = (f.rs_clean + f.rs_corrected + f.rs_failed).max(1);
        println!(
            "SNR {snr:4.1} dB: reported {:5.1} dB, good {good}, RS clean {} corr {} failed {} ({:.1}% bad)",
            st.snr_db, f.rs_clean, f.rs_corrected, f.rs_failed,
            100.0 * f.rs_failed as f64 / tot as f64
        );
    }
}

// The narrow channels (62.5 to 667 kHz): the same demodulator at a lower rate. A carrier is
// 34.9 Hz at 62.5 kHz in 2K, so an offset of a few hundred Hz is tens of carriers.
#[test]
fn narrow_62_khz_off_frequency() {
    let (good, st) = run_bw(0.0625, qpsk12(), 400, 610.0, 30.0, 777, false, 0.0, None);
    assert!(good > 200, "{good} good packets, {st:?}");
    assert_eq!(st.fec.rs_failed, 0);
}

/// Every narrow channel, 7.5 % of its width off frequency.
#[test]
fn narrow_channels_far_off_frequency() {
    for bw in datv_dvbt::params::NARROW_MHZ {
        for side in [-1.0, 1.0] {
            let cfo = side * 0.075 * bw * 1e6;
            let (good, st) = run_bw(bw, qpsk12(), 400, cfo, 30.0, 777, false, 0.0, None);
            assert!(good > 200, "{bw} {cfo}: {good} good packets, {st:?}");
            assert_eq!(st.fec.rs_failed, 0, "{bw} {cfo}");
        }
    }
}

#[test]
fn narrow_333_khz_through_the_front_end() {
    // 1/3 MHz channel, radio at 6x (2.29 Msps), tuned 500 kHz above it, 1.2 kHz off
    let (good, st) = run_bw(
        0.333,
        qpsk12(),
        300,
        1_200.0,
        30.0,
        321,
        false,
        0.0,
        Some((6, 500e3)),
    );
    assert!(good > 80, "{good} good packets, {st:?}");
    assert_eq!(st.fec.rs_failed, 0);
}

#[test]
fn a_false_lock_is_given_up() {
    // noise with a cyclic prefix looks like DVB-T to the acquisition, but has no TPS; without a
    // limit the receiver would wait for them for good
    let mut rng = Rng(3);
    let mut x = Vec::new();
    for _ in 0..600 {
        let s: Vec<C32> = (0..2048)
            .map(|_| C32::new(rng.gauss() as f32, rng.gauss() as f32) * 0.7)
            .collect();
        x.extend_from_slice(&s[2048 - 64..]);
        x.extend_from_slice(&s);
    }
    let mut rx = DvbtReceiver::new(6.0);
    let mut locked = false;
    for c in x.chunks(16384) {
        rx.feed(c);
        locked |= rx.status().state == 1;
    }
    assert!(locked, "this test needs a false lock");
    assert!(rx.status().reacquisitions > 0);
    // and a signal after it is received
    let mut p = qpsk12();
    p.guard = GI_32;
    let mut g = Generator::new(p, test_ts_source(5, 0x1234, "W7TEST"));
    let (mut sym, mut ts) = (Vec::new(), Vec::new());
    for _ in 0..900 {
        g.next_symbol(&mut sym);
        rx.feed(&sym);
        rx.take_packets(&mut ts);
    }
    assert!(check(&ts, &reference(2000)) > 200);
}

#[test]
fn large_and_small_inputs_give_the_same_packets() {
    // from 16384 samples on, the decoder runs on a thread of its own
    for (modulation, rate) in [(QPSK, R23), (QAM64, R78)] {
        let p = Params {
            guard: GI_32,
            modulation,
            cr_hp: rate,
            cr_lp: rate,
            ..qpsk12()
        };
        let mut g = Generator::new(p, test_ts_source(5, 0x1234, "W7TEST"));
        let (mut sym, mut x) = (Vec::new(), Vec::new());
        for _ in 0..700 {
            g.next_symbol(&mut sym);
            x.extend_from_slice(&sym);
        }
        let run = |size: usize| {
            let mut rx = DvbtReceiver::new(8.0);
            let mut ts = Vec::new();
            for c in x.chunks(size) {
                rx.feed(c);
                rx.take_packets(&mut ts);
            }
            let st = rx.status();
            assert_eq!((st.detect, st.packets_out), (3, (ts.len() / 188) as u64));
            ts
        };
        let small = run(4096);
        assert!(check(&small, &reference(20_000)) > 500);
        assert!(small.chunks(188).all(|p| p[1] & 0x80 == 0));
        assert_eq!(small, run(65536));
    }
}
