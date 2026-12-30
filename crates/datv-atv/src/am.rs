// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! AM: the picture carrier is found and followed, and the picture is read in phase with it.
//!
//! Transmitters send both sidebands whole, or the lower one only up to 0.75 MHz from the carrier
//! (vestigial, as in television). The filter falls through the carrier, so that what both
//! sidebands carry counts once, and both kinds come out right.
//!
//! The sound carrier, 4.5 to 6.5 MHz above, comes out as a subcarrier like the one in FM-ATV.

use std::f64::consts::{PI, TAU};

use crate::dsp::{dot, turns};

/// Samples per step of the carrier loop: 3.2 us, less than a sync pulse.
const BLOCK: usize = 64;
/// The carrier is looked for this far from where it should be (Hz).
pub(crate) const REACH_HZ: f64 = 100e3;
/// Blocks looked at to find it: 6.5 ms, a hundred lines.
const SEARCH: usize = 2048;
/// The carrier's least share of the power near it: with less there is none.
pub(crate) const SHARE: f64 = 0.3;
/// The loop's natural frequency, in radians per block: about 800 Hz.
const LOOP: f64 = 0.016;

pub(crate) struct AmFrontEnd {
    rate_hz: f64,
    /// Where the carrier should be, in turns per sample.
    nominal: f64,
    /// Oscillator: phase, and what it adds per sample.
    phase: f64,
    step: f64,
    locked: bool,
    /// Block means while the carrier is being looked for.
    found: Vec<(f32, f32)>,
    /// Slow means of the block means' real part and size, for the level and the lock.
    level: f64,
    size: f64,
    taps: (Vec<f32>, Vec<f32>),
    /// Input not used yet, and the filter's samples.
    input: Vec<(f32, f32)>,
    re: Vec<f32>,
    im: Vec<f32>,
}

/// The part of the band around the carrier (Hz) that a radio takes in: down to `below`, up to
/// `above`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Sidebands {
    pub(crate) below: f64,
    pub(crate) above: f64,
}

impl Sidebands {
    /// For a carrier `offset_hz` below the tuning of a radio with `usable_hz` around it.
    pub(crate) fn new(offset_hz: f64, usable_hz: f64) -> Self {
        let half = usable_hz / 2.0;
        Self {
            below: (half - offset_hz).clamp(0.1e6, 0.75e6),
            above: (half + offset_hz).clamp(0.5e6, 6.9e6),
        }
    }
}

impl AmFrontEnd {
    pub(crate) fn new(rate_hz: f64, offset_hz: f64, bands: Sidebands) -> Self {
        // the narrower the slope through the carrier, the longer the filter
        let n = if bands.below > 0.6e6 { 64 } else { 128 };
        Self {
            rate_hz,
            nominal: -offset_hz / rate_hz,
            phase: 0.0,
            step: -offset_hz / rate_hz,
            locked: false,
            found: Vec::with_capacity(SEARCH),
            level: 0.0,
            size: 0.0,
            taps: filter(n, bands.below / rate_hz, bands.above / rate_hz),
            input: Vec::new(),
            re: vec![0.0; n / 2],
            im: vec![0.0; n / 2],
        }
    }

    /// How far the carrier is above where it should be (Hz); 0 without one.
    pub(crate) fn carrier_hz(&self) -> f64 {
        if self.locked {
            (self.step - self.nominal) * self.rate_hz
        } else {
            0.0
        }
    }

    /// Appends the picture to `out`, a value per sample: the carrier's height is 1 on average,
    /// and more of it is a lower value, so that the sync pulses of the usual transmitters
    /// (negative modulation) point down as they do in the picture signal itself.
    pub(crate) fn process(&mut self, iq: &[(f32, f32)], out: &mut Vec<f32>) {
        self.input.extend_from_slice(iq);
        let input = std::mem::take(&mut self.input);
        let mut blocks = input.chunks_exact(BLOCK);
        for b in &mut blocks {
            self.block(b);
            let n = self.taps.0.len();
            let gain = -2.0 / self.level.max(1e-6) as f32; // (the slope halves everything)
            for k in 0..(self.re.len() + 1).saturating_sub(n) {
                let (r, i) = (&self.re[k..k + n], &self.im[k..k + n]);
                out.push(gain * (dot(r, &self.taps.0) - dot(i, &self.taps.1)));
            }
            let used = (self.re.len() + 1).saturating_sub(n);
            self.re.drain(..used);
            self.im.drain(..used);
        }
        self.input.extend_from_slice(blocks.remainder());
    }

    /// Turns a block to the carrier and follows it.
    fn block(&mut self, b: &[(f32, f32)]) {
        let (s, c) = (self.phase * TAU).sin_cos();
        let (mut s, mut c) = (s as f32, c as f32);
        let (ds, dc) = (self.step * TAU).sin_cos();
        let (ds, dc) = (ds as f32, dc as f32);
        let (mut sr, mut si) = (0.0f32, 0.0f32);
        for v in b {
            let ok = v.0.is_finite() && v.1.is_finite();
            let (x, y) = if ok { *v } else { (0.0, 0.0) };
            let (r, i) = (x * c + y * s, y * c - x * s);
            self.re.push(r);
            self.im.push(i);
            sr += r;
            si += i;
            (s, c) = (s * dc + c * ds, c * dc - s * ds);
        }
        self.phase = (self.phase + self.step * BLOCK as f64).fract();
        let m = (sr / BLOCK as f32, si / BLOCK as f32);
        if !self.locked {
            self.found.push(m);
            if self.found.len() == SEARCH {
                let block_hz = self.rate_hz / BLOCK as f64;
                if let Some((hz, share, level)) = carrier(&self.found, block_hz, REACH_HZ) {
                    if share > SHARE {
                        self.locked = true;
                        self.step = self.nominal + hz / self.rate_hz;
                        (self.level, self.size) = (level, level);
                    }
                }
                self.found.clear();
            }
            return;
        }
        // error in turns, and the loop: phase and frequency
        let e = f64::from(turns(m.0, m.1));
        self.phase += 2f64.sqrt() * LOOP * e;
        self.step += LOOP * LOOP * e / BLOCK as f64;
        // over 20 ms, a field
        let k = 1.0 / 6000.0;
        self.level += k * (f64::from(m.0) - self.level);
        self.size += k * (f64::from(m.0.hypot(m.1)) - self.size);
        let off = (self.step - self.nominal).abs() * self.rate_hz > 1.5 * REACH_HZ;
        if off || self.level < 0.5 * self.size {
            self.locked = false;
            self.step = self.nominal;
        }
    }
}

/// The strongest line within `reach` Hz of 0: its frequency, its share of the power, its height.
pub(crate) fn carrier(x: &[(f32, f32)], rate_hz: f64, reach: f64) -> Option<(f64, f64, f64)> {
    let mean = x
        .iter()
        .map(|v| f64::from(v.0 * v.0 + v.1 * v.1))
        .sum::<f64>()
        / x.len().max(1) as f64;
    // no more of the band than needed
    let k = ((rate_hz / (3.0 * reach)) as usize).max(1);
    let mut x: Vec<(f64, f64)> = x
        .chunks_exact(k)
        .map(|c| {
            let s = c.iter().fold((0.0, 0.0), |a, v| (a.0 + v.0, a.1 + v.1));
            (f64::from(s.0) / k as f64, f64::from(s.1) / k as f64)
        })
        .collect();
    let rate_hz = rate_hz / k as f64;
    let size = (x.len() + 1).next_power_of_two() / 2;
    if !mean.is_finite() || mean <= 1e-12 || size < 64 {
        return None;
    }
    x.truncate(size);
    let n = size as f64;
    // Hann window: its lines are two steps wide
    for (i, v) in x.iter_mut().enumerate() {
        let w = (1.0 - (TAU * i as f64 / n).cos()) / n;
        *v = (v.0 * w, v.1 * w);
    }
    let step = rate_hz / n;
    let lines = fft(&x);
    let last = ((reach / step) as usize).min(size / 2 - 1);
    let (mut best, mut top) = (0.0, 0.0);
    for i in (0..=last).chain(size - last..size) {
        let h = lines[i].0.hypot(lines[i].1);
        if h > top {
            let i = if i > size / 2 { i as f64 - n } else { i as f64 };
            (best, top) = (i * step, h);
        }
    }
    // between two lines: closer and closer to the top
    let height = |hz: f64| {
        let (ds, dc) = (TAU * hz / rate_hz).sin_cos();
        let (mut s, mut c) = (0.0f64, 1.0f64);
        let (mut a, mut b) = (0.0, 0.0);
        for v in &x {
            a += v.0 * c + v.1 * s;
            b += v.1 * c - v.0 * s;
            (s, c) = (s * dc + c * ds, c * dc - s * ds);
        }
        a.hypot(b)
    };
    let mut d = step / 2.0;
    while d > step / 100.0 {
        for hz in [best - d, best + d] {
            let h = height(hz);
            if h > top {
                (best, top) = (hz, h);
            }
        }
        d /= 2.0;
    }
    Some((best, top * top / mean, top))
}

/// The spectrum of a power of two of samples.
fn fft(x: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let n = x.len();
    let bits = n.trailing_zeros();
    let mut y: Vec<(f64, f64)> = (0..n)
        .map(|i| x[i.reverse_bits() >> (usize::BITS - bits)])
        .collect();
    let mut half = 1;
    while half < n {
        let turn: Vec<(f64, f64)> = (0..half)
            .map(|k| {
                let (s, c) = (PI * k as f64 / half as f64).sin_cos();
                (c, -s)
            })
            .collect();
        for part in y.chunks_exact_mut(2 * half) {
            let (a, b) = part.split_at_mut(half);
            for ((a, b), t) in a.iter_mut().zip(b).zip(&turn) {
                let v = (b.0 * t.0 - b.1 * t.1, b.0 * t.1 + b.1 * t.0);
                *b = (a.0 - v.0, a.1 - v.1);
                *a = (a.0 + v.0, a.1 + v.1);
            }
        }
        half *= 2;
    }
    y
}

/// `n` complex taps, in real and imaginary parts, that let `-below..above` through (in turns per
/// sample), with a straight slope from `-below` to `below`.
fn filter(n: usize, below: f64, above: f64) -> (Vec<f32>, Vec<f32>) {
    let half = n as f64 / 2.0;
    // the edge at the top takes as much room as the window's own slope
    let above = above.min(0.45);
    let mut re = Vec::with_capacity(n);
    let mut im = Vec::with_capacity(n);
    for i in 0..n {
        // in the order in which `dot` meets the samples: the newest last
        let t = half - i as f64;
        let w = if t.abs() < half {
            0.42 + 0.5 * (PI * t / half).cos() + 0.08 * (TAU * t / half).cos()
        } else {
            0.0
        };
        // the slope is a step at 0, averaged over 2 * below
        let spread = sinc(2.0 * below * t);
        // integral of e^(j 2 pi f t) from 0 to above
        let (r, q) = if t == 0.0 {
            (above, 0.0)
        } else {
            let p = TAU * above * t;
            let d = TAU * t;
            // the lower end is smeared by the slope, the upper one is not
            (p.sin() / d, (spread - p.cos()) / d)
        };
        // (at 0 both ends are there in full; the slope only changes the odd part)
        re.push((w * r) as f32);
        im.push((w * q) as f32);
    }
    (re, im)
}

fn sinc(x: f64) -> f64 {
    if x == 0.0 {
        1.0
    } else {
        (PI * x).sin() / (PI * x)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The picture's level at one frequency (turns per sample), for a sideband on either side.
    fn gain(f: &(Vec<f32>, Vec<f32>), at: f64) -> f64 {
        let (mut a, mut b) = (0.0, 0.0);
        for (i, (r, q)) in f.0.iter().zip(&f.1).enumerate() {
            let (s, c) = (TAU * at * i as f64).sin_cos();
            let (r, q) = (f64::from(*r), f64::from(*q));
            a += r * c - q * s;
            b += r * s + q * c;
        }
        a.hypot(b)
    }

    #[test]
    fn both_sidebands_count_once() {
        for (n, below) in [(64, 0.75e6), (128, 0.3e6)] {
            let f = filter(n, below / 20e6, 5.5e6 / 20e6);
            for mhz in [0.0, 0.1, 0.3, 0.6, 1.0, 2.0, 4.0, 4.8] {
                let sum = gain(&f, mhz / 20.0) + gain(&f, -mhz / 20.0);
                assert!((sum - 1.0).abs() < 0.02, "{mhz}: {sum}");
            }
            assert!(gain(&f, -1.6 / 20.0) < 0.01);
            assert!(gain(&f, 6.6 / 20.0) < 0.01);
        }
    }

    #[test]
    fn follows_the_carrier() {
        for (offset, error) in [(0.0, 30e3), (3e6, -70e3), (-2e6, 0.0)] {
            let mut fe = AmFrontEnd::new(20e6, offset, Sidebands::new(offset, 18e6));
            let iq: Vec<_> = (0..1_000_000)
                .map(|n| {
                    let t = n as f64 / 20e6;
                    let a = 0.3 * (1.0 + 0.5 * (TAU * 1e6 * t).sin());
                    let p = TAU * (error - offset) * t + 1.0;
                    ((a * p.cos()) as f32, (a * p.sin()) as f32)
                })
                .collect();
            let mut out = Vec::new();
            for c in iq.chunks(10_007) {
                fe.process(c, &mut out);
            }
            assert!(
                (fe.carrier_hz() - error).abs() < 50.0,
                "{}",
                fe.carrier_hz()
            );
            assert!((out.len() as i64 - 1_000_000).abs() < 64);
            // out[n] belongs to iq[n]
            for (n, v) in out.iter().enumerate().skip(900_000) {
                let want = -1.0 - 0.5 * (TAU * 1e6 * n as f64 / 20e6).sin();
                assert!((f64::from(*v) - want).abs() < 0.03, "{n}: {v} {want}");
            }
        }
    }

    #[test]
    fn noise_has_no_carrier() {
        let mut rng = crate::gen::Noise::new(3);
        let mut fe = AmFrontEnd::new(20e6, 0.0, Sidebands::new(0.0, 18e6));
        for _ in 0..20 {
            let x: Vec<_> = (0..100_000)
                .map(|_| (rng.gauss() as f32, rng.gauss() as f32))
                .collect();
            fe.process(&x, &mut Vec::new());
            assert!(!fe.locked);
        }
    }
}
