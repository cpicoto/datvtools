// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! Synthetic radio input: any number of DVB-T and DVB-T2 channels in noise, with a DC offset
//! and an I/Q imbalance, at any sample rate.
#![allow(dead_code)]

use datv_dvbt::gen::test_ts_source;
use datv_dvbt::params::{exact_bw_mhz, Params, GI_4, MODE_2K, QPSK, R12};
use datv_dvbt2::frontend::Resampler;
use datv_dvbt2::{native_rate_hz, Complex32 as C32};

/// Noise per component, in steps of the 8-bit samples.
pub const NOISE: f64 = 2.0;

/// A transmission at its native rate, of average power 1.
#[derive(Clone)]
pub struct Channel {
    pub bw: f64,
    pub native: f64,
    pub iq: Vec<C32>,
}

fn channel(bw: f64, mut iq: Vec<C32>) -> Channel {
    let p: f64 = iq.iter().map(|v| f64::from(v.norm_sqr())).sum::<f64>() / iq.len() as f64;
    let g = (1.0 / p.sqrt()) as f32;
    iq.iter_mut().for_each(|v| *v *= g);
    Channel {
        bw,
        native: native_rate_hz(exact_bw_mhz(bw)),
        iq,
    }
}

/// DVB-T 2K, GI 1/4, QPSK 1/2, naming its service `name`; at least `seconds` long.
pub fn dvbt(bw: f64, seconds: f64, name: &str) -> Channel {
    dvbt_mode(bw, seconds, name, MODE_2K)
}

pub fn dvbt_mode(bw: f64, seconds: f64, name: &str, mode: u8) -> Channel {
    let p = Params {
        mode,
        guard: GI_4,
        modulation: QPSK,
        cr_hp: R12,
        cr_lp: R12,
        ..Params::default()
    };
    let mut gen = datv_dvbt::gen::Generator::new(p, test_ts_source(1, 0x0101, name));
    let need = (seconds * native_rate_hz(exact_bw_mhz(bw))) as usize;
    let (mut iq, mut sym) = (Vec::new(), Vec::new());
    while iq.len() < need {
        gen.next_symbol(&mut sym);
        iq.extend_from_slice(&sym);
    }
    channel(bw, iq)
}

/// DVB-T2 as the tezuka firmware sends it (2K, QPSK 1/2, GI 1/32, PP4); at least `seconds`
/// long.
pub fn dvbt2(bw: f64, seconds: f64) -> Channel {
    let mut g = dvbt2_generator();
    let need = (seconds * native_rate_hz(exact_bw_mhz(bw))) as usize;
    let bytes = g.frame_bytes() * need.div_ceil(g.frame_samples());
    let mut s = 5u32;
    let ts: Vec<u8> = (0..bytes)
        .map(|i| match i % 188 {
            0 => 0x47,
            1 => 0x01,
            2 => 0x00,
            3 => 0x10 | ((i / 188) as u8 & 15),
            _ => {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (s >> 24) as u8
            }
        })
        .collect();
    let fb = g.frame_bytes();
    channel(bw, ts.chunks(fb).flat_map(|f| g.frame_iq(f)).collect())
}

/// The same with this transport stream, and null packets up to the end of a frame and for two
/// frames more.
pub fn dvbt2_of(bw: f64, ts: &[u8]) -> Channel {
    let mut g = dvbt2_generator();
    let fb = g.frame_bytes();
    let mut ts = ts.to_vec();
    let end = (ts.len().div_ceil(fb) + 2) * fb;
    while ts.len() < end {
        ts.extend([0x47, 0x1F, 0xFF, 0x10]);
        ts.resize(ts.len() + 184, 0xFF);
    }
    ts.truncate(end);
    channel(bw, ts.chunks(fb).flat_map(|f| g.frame_iq(f)).collect())
}

fn dvbt2_generator() -> datv_dvbt2::gen::Generator {
    let mut cfg = datv_dvbt2::gen::default_cfg(0, 0, 0, 24);
    cfg.pp = 4;
    cfg.l1_mod = 0;
    cfg.t2_version = 0;
    cfg.fec_blocks = 5;
    datv_dvbt2::gen::Generator::new(&cfg).expect("generator")
}

/// A channel in the radio input.
pub struct Part<'a> {
    pub channel: &'a Channel,
    /// Offset from the radio's tuning, Hz.
    pub offset_hz: f64,
    /// Power density over that of the noise, dB.
    pub snr_db: f64,
    /// When it starts, in seconds.
    pub at: f64,
}

/// What the radio adds.
#[derive(Clone, Copy, Default)]
pub struct Radio {
    pub rate: f64,
    pub dc: f32,
    /// Bare carriers: offset (Hz) and amplitude.
    pub carriers: &'static [(f64, f32)],
    /// Q is this much weaker than I (0.05: an image 32 dB down).
    pub imbalance: f32,
    pub seed: u64,
}

/// `seconds` of signed 8-bit I/Q.
pub fn capture(radio: Radio, parts: &[Part<'_>], seconds: f64) -> Vec<i8> {
    let n = (seconds * radio.rate) as usize;
    let mut x = vec![C32::new(0.0, 0.0); n];
    let mut up = Vec::new();
    for p in parts {
        let c = p.channel;
        // the occupied part of the native rate
        let density = 10f64.powf(p.snr_db / 10.0) * 2.0 * NOISE * NOISE / radio.rate;
        let amp = (density * c.native * 1705.0 / 2048.0).sqrt() as f32;
        up.clear();
        let mut r = Resampler::new(c.native, radio.rate, c.native * 0.45);
        r.process(&c.iq, &mut up);
        let start = (p.at * radio.rate) as usize;
        add(
            &mut x,
            start,
            up.iter().map(|v| v * amp),
            p.offset_hz / radio.rate,
        );
    }
    for &(f, a) in radio.carriers {
        let tone = std::iter::repeat_n(C32::new(a, 0.0), n);
        add(&mut x, 0, tone, f / radio.rate);
    }
    let mut s = radio.seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut uniform = || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        (s >> 32) as f32 / 4_294_967_296.0
    };
    let mut out = Vec::with_capacity(2 * n);
    for v in x {
        let r = NOISE as f32 * (-2.0 * uniform().max(1e-9).ln()).sqrt();
        let a = std::f32::consts::TAU * uniform();
        let q = |x: f32| x.round().clamp(-127.0, 127.0) as i8;
        out.push(q(v.re + r * a.cos() + radio.dc));
        out.push(q(v.im * (1.0 - radio.imbalance) + r * a.sin() - radio.dc));
    }
    out
}

/// Adds `y`, shifted by `f` cycles per sample, to `x` from sample `start` on.
fn add(x: &mut [C32], start: usize, y: impl Iterator<Item = C32>, f: f64) {
    for (k, (x, y)) in x.iter_mut().skip(start).zip(y).enumerate() {
        let a = std::f64::consts::TAU * (f * k as f64).fract();
        *x += y * C32::new(a.cos() as f32, a.sin() as f32);
    }
}
