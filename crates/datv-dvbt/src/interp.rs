// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Kristijonas Adomaitis and OnAir contributors
// Rust port for datvrepeater (C) 2026 cpicoto. Based on OnAir by Kristijonas Adomaitis - https://on-air.dev

//! Frequency interpolation of a pilot-grid channel estimate (`GridInterpolator` and `delaySpan`
//! of `core/src/t2/t2ofdm.cpp`).

use std::sync::Arc;

use rustfft::num_complex::{Complex32 as C32, Complex64};
use rustfft::{Fft, FftPlanner};

fn bessel0(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0f64, 1.0f64);
    let q = x * x / 4.0;
    for k in 1..40 {
        term *= q / (k as f64 * k as f64);
        sum += term;
    }
    sum
}

const K_HALF: usize = 8;

/// `exp(j (phase + step k))` for k = 0, 1, ...: turned on from one to the next in `f64`, which
/// is many times faster than a sine and cosine each and exact to `f32` over a symbol.
pub(crate) fn turns(phase: f64, step: f64) -> impl Iterator<Item = C32> {
    let by = Complex64::from_polar(1.0, step);
    let mut at = Complex64::from_polar(1.0, phase);
    std::iter::repeat_with(move || {
        let v = C32::new(at.re as f32, at.im as f32);
        at *= by;
        v
    })
}

/// Polyphase interpolator from a grid every `S` carriers to every carrier, with optional
/// delay-domain smoothing (a lowpass along the grid) around a delay centre `tau0`.
#[derive(Default)]
pub struct GridInterpolator {
    s: usize,
    cut: f64,
    smooth_half: usize,
    taps: Vec<f32>,
    delta: Vec<bool>,
    smooth: Vec<f32>,
}

impl GridInterpolator {
    fn build(&mut self, s: usize, cutoff: f64) {
        self.s = s;
        self.cut = cutoff;
        let t = 2 * K_HALF;
        let beta = 5.0;
        self.taps = vec![0.0; s * t];
        for p in 0..s {
            let frac = p as f64 / s as f64;
            let h: Vec<f64> = (0..t)
                .map(|ti| {
                    let x = frac - (ti as f64 - (K_HALF as f64 - 1.0));
                    let sinc = if x.abs() < 1e-12 {
                        1.0
                    } else {
                        (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
                    };
                    let r = x / K_HALF as f64;
                    let w = if r.abs() >= 1.0 {
                        0.0
                    } else {
                        bessel0(beta * (1.0 - r * r).sqrt()) / bessel0(beta)
                    };
                    sinc * w
                })
                .collect();
            let sum: f64 = h.iter().sum();
            for ti in 0..t {
                self.taps[p * t + ti] = (h[ti] / sum) as f32;
            }
        }
        self.delta = (0..s)
            .map(|p| {
                let row = &self.taps[p * t..(p + 1) * t];
                (row[K_HALF - 1] - 1.0).abs() < 1e-5
                    && row
                        .iter()
                        .enumerate()
                        .all(|(i, &v)| i == K_HALF - 1 || v.abs() <= 1e-5)
            })
            .collect();
        self.smooth_half = if cutoff >= 0.9 {
            0
        } else {
            ((5.0 / cutoff).ceil() as usize).clamp(6, 48)
        };
        self.smooth.clear();
        if self.smooth_half > 0 {
            let sh = self.smooth_half;
            let l = 2 * sh + 1;
            let h: Vec<f64> = (0..l)
                .map(|i| {
                    let x = i as f64 - sh as f64;
                    let a = cutoff * x;
                    let sinc = if a.abs() < 1e-12 {
                        1.0
                    } else {
                        (std::f64::consts::PI * a).sin() / (std::f64::consts::PI * a)
                    };
                    let r = x / (sh as f64 + 1.0);
                    sinc * bessel0(beta * (1.0 - r * r).max(0.0).sqrt()) / bessel0(beta)
                })
                .collect();
            let sum: f64 = h.iter().sum();
            self.smooth = h.iter().rev().map(|v| (v / sum) as f32).collect();
        }
    }

    /// `grid[n]` is the channel at carrier `S * n`; writes `h[k]`, k = 0..K. `cutoff` (0..1)
    /// narrows the delay passband to `cutoff * N / (2 S)` samples around `tau0`.
    #[allow(clippy::too_many_arguments)]
    pub fn run(
        &mut self,
        grid: &[C32],
        s: usize,
        k_count: usize,
        n_fft: usize,
        tau0: f64,
        h_out: &mut Vec<C32>,
        cutoff: f64,
    ) {
        let cutoff = cutoff.clamp(0.05, 1.0);
        if s != self.s || (cutoff - self.cut).abs() > 1e-9 {
            self.build(s, cutoff);
        }
        let m = grid.len();
        let t = 2 * K_HALF;
        let pad = self.smooth_half + K_HALF + 2;
        let mp = m + 2 * pad;
        let mut pre = vec![C32::new(0.0, 0.0); mp];
        let step = 2.0 * std::f64::consts::PI * s as f64 * tau0 / n_fft as f64;
        for ((p, g), t) in pre[pad..].iter_mut().zip(grid).zip(turns(0.0, step)) {
            *p = g * t;
        }
        // odd reflection about both edges keeps linear trends
        for i in 1..=pad {
            let a = i.min(m - 1);
            let b = (m - 1).saturating_sub(i);
            pre[pad - i] = pre[pad] * 2.0 - pre[pad + a];
            pre[pad + m - 1 + i] = pre[pad + m - 1] * 2.0 - pre[pad + b];
        }
        // stage 1: delay-domain smoothing; g(n) addressed as src[base + n]
        let (src, base): (Vec<C32>, usize) = if self.smooth_half > 0 {
            let sh = self.smooth_half;
            let out_n = m + 2 * (K_HALF + 2);
            let start = pad - (K_HALF + 2) - sh;
            let mut sm = vec![C32::new(0.0, 0.0); out_n];
            // tap by tap over all outputs, which vectorises
            for (j, &hv) in self.smooth.iter().enumerate() {
                for (o, x) in sm.iter_mut().zip(&pre[start + j..]) {
                    *o += x * hv;
                }
            }
            (sm, K_HALF + 2)
        } else {
            (pre, pad)
        };
        // stage 2: polyphase interpolation
        let mut out = vec![C32::new(0.0, 0.0); s * m + s];
        let mut row = vec![C32::new(0.0, 0.0); m];
        for p in 0..s {
            if self.delta[p] {
                for n in 0..m {
                    out[n * s + p] = src[base + n];
                }
                continue;
            }
            let h = &self.taps[p * t..(p + 1) * t];
            row.fill(C32::new(0.0, 0.0));
            for (ti, &hv) in h.iter().enumerate() {
                for (o, x) in row.iter_mut().zip(&src[base + 1 - K_HALF + ti..]) {
                    *o += x * hv;
                }
            }
            for (n, &v) in row.iter().enumerate() {
                out[n * s + p] = v;
            }
        }
        // post-rotation
        h_out.resize(k_count, C32::new(0.0, 0.0));
        let step = -2.0 * std::f64::consts::PI * tau0 / n_fft as f64;
        for ((h, v), t) in h_out.iter_mut().zip(&out).zip(turns(0.0, step)) {
            *h = v * t;
        }
    }
}

/// Inverse FFTs of size N, cached.
pub struct DelayTool {
    n: usize,
    ifft: Arc<dyn Fft<f32>>,
    buf: Vec<C32>,
}

impl DelayTool {
    /// For FFT size `n`.
    pub fn new(n: usize) -> Self {
        Self {
            n,
            ifft: FftPlanner::new().plan_fft_inverse(n),
            buf: vec![C32::new(0.0, 0.0); n],
        }
    }

    /// Delay extent of the channel: samples (relative to `centre`) where the power-delay profile
    /// is significant. `None` if there is no clear profile.
    pub fn delay_span(
        &mut self,
        h: &[C32],
        search_lo: i32,
        search_hi: i32,
        centre: i32,
    ) -> Option<(i32, i32)> {
        let n = self.n;
        self.buf.iter_mut().for_each(|v| *v = C32::new(0.0, 0.0));
        let kk = h.len() as i64;
        for (k, v) in h.iter().enumerate() {
            let f = k as i64 - (kk - 1) / 2;
            let b = f.rem_euclid(n as i64) as usize;
            self.buf[b] = *v;
        }
        self.ifft.process(&mut self.buf);
        let pw: Vec<f32> = self.buf.iter().map(|v| v.norm_sqr()).collect();
        let peak = pw.iter().copied().fold(0.0f32, f32::max) as f64;
        let idx = |t: i32| ((t + centre) as i64).rem_euclid(n as i64) as usize;
        let mut tmp: Vec<f32> = (search_lo..=search_hi).map(|t| pw[idx(t)]).collect();
        if tmp.len() < 16 {
            tmp = pw.clone();
        }
        let mid = tmp.len() / 2;
        tmp.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
        let floor_p = tmp[mid] as f64 * 1.5;
        let thr = (floor_p * 12.0).max(peak * 3e-4);
        if peak < floor_p * 30.0 {
            return None;
        }
        let mut span: Option<(i32, i32)> = None;
        for t in search_lo..=search_hi {
            if pw[idx(t)] as f64 > thr {
                span = Some(match span {
                    None => (t, t),
                    Some((a, b)) => (a.min(t), b.max(t)),
                });
            }
        }
        span
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpolates_a_pure_delay() {
        // a single path delayed by 20 samples: H[k] = exp(-j 2 pi k 20 / N)
        let (n, k_count, s) = (2048usize, 1705usize, 3usize);
        let hk = |k: usize| {
            let a = -2.0 * std::f64::consts::PI * k as f64 * 20.0 / n as f64;
            C32::new(a.cos() as f32, a.sin() as f32)
        };
        let grid: Vec<C32> = (0..k_count.div_ceil(3) + 1).map(|i| hk(i * s)).collect();
        let mut gi = GridInterpolator::default();
        let mut h = Vec::new();
        gi.run(&grid, s, k_count, n, 20.0, &mut h, 1.0);
        let err: f32 = (50..k_count - 50)
            .map(|k| (h[k] - hk(k)).norm())
            .fold(0.0, f32::max);
        assert!(err < 0.02, "{err}");
        gi.run(&grid, s, k_count, n, 20.0, &mut h, 0.2);
        let err: f32 = (100..k_count - 100)
            .map(|k| (h[k] - hk(k)).norm())
            .fold(0.0, f32::max);
        assert!(err < 0.02, "narrow {err}");
    }
}
