// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! Filters and small helpers shared by the video and audio paths.

use std::f64::consts::{PI, TAU};

/// Low-pass FIR (Blackman window, DC gain 1). `cutoff` is the -6 dB point as a fraction of the
/// sample rate; the transition is about `5.5 / taps` wide.
pub(crate) fn low_pass(taps: usize, cutoff: f64) -> Vec<f64> {
    let mid = (taps - 1) as f64 / 2.0;
    let mut h: Vec<f64> = (0..taps)
        .map(|i| sinc_window(i as f64 - mid, mid + 1.0, cutoff))
        .collect();
    let sum: f64 = h.iter().sum();
    h.iter_mut().for_each(|v| *v /= sum);
    h
}

/// The windowed sinc at `x` samples from its middle, zero from `half` samples on.
pub(crate) fn sinc_window(x: f64, half: f64, cutoff: f64) -> f64 {
    if x.abs() >= half {
        return 0.0;
    }
    let s = if x == 0.0 {
        2.0 * cutoff
    } else {
        (TAU * cutoff * x).sin() / (PI * x)
    };
    let w = 0.42 + 0.5 * (PI * x / half).cos() + 0.08 * (TAU * x / half).cos();
    s * w
}

/// Dot product in lanes, which the compiler turns into vector code.
#[inline]
pub(crate) fn dot(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len().min(b.len());
    let (a, b) = (&a[..n], &b[..n]);
    const LANES: usize = 8;
    let mut acc = [0.0f32; LANES];
    let (ca, cb) = (a.chunks_exact(LANES), b.chunks_exact(LANES));
    let tail: f32 = ca
        .remainder()
        .iter()
        .zip(cb.remainder())
        .map(|(x, y)| x * y)
        .sum();
    for (x, y) in ca.zip(cb) {
        for k in 0..LANES {
            acc[k] += x[k] * y[k];
        }
    }
    acc.iter().sum::<f32>() + tail
}

/// `half` is the first half of a symmetric filter with its middle; `x` holds `2 * half.len() - 2`
/// samples more than `out`.
pub(crate) fn symmetric_fir(half: &[f32], x: &[f32], out: &mut [f32]) {
    let n = out.len();
    let m = half.len() - 1;
    for (o, v) in out.iter_mut().zip(&x[m..m + n]) {
        *o = half[m] * v;
    }
    for (k, h) in half[..m].iter().enumerate() {
        let (a, b) = (&x[k..k + n], &x[2 * m - k..2 * m - k + n]);
        for ((o, p), q) in out.iter_mut().zip(a).zip(b) {
            *o += h * (p + q);
        }
    }
}

/// Angle of `(x, y)` in turns (-0.5..0.5), to about 1e-6 turns; without branches, so that a loop
/// over it becomes vector code.
#[inline]
pub(crate) fn turns(x: f32, y: f32) -> f32 {
    let (ax, ay) = (x.abs(), y.abs());
    let (lo, hi) = if ax < ay { (ax, ay) } else { (ay, ax) };
    let t = lo / (hi + 1e-30);
    let u = t * t;
    // atan(t) / t on 0..1 (minimax), over 2 pi
    let p = 0.002_866_225_7_f32;
    let p = p * u - 0.016_165_737;
    let p = p * u + 0.042_909_614;
    let p = p * u - 0.075_289_64;
    let p = p * u + 0.106_562_64;
    let p = p * u - 0.142_089;
    let p = p * u + 0.199_935_51;
    let p = p * u - 0.333_331_45;
    let a = (p * u + 1.0) * t * (1.0 / std::f32::consts::TAU);
    let a = if ax < ay { 0.25 - a } else { a };
    let a = if x < 0.0 { 0.5 - a } else { a };
    if y < 0.0 {
        -a
    } else {
        a
    }
}

/// Samples with the number of the first one kept, so that positions stay valid as old samples go.
#[derive(Default)]
pub(crate) struct Tape {
    pub(crate) data: Vec<f32>,
    pub(crate) base: u64,
}

impl Tape {
    pub(crate) fn end(&self) -> u64 {
        self.base + self.data.len() as u64
    }

    /// Forgets samples before `pos`, now and then rather than every time.
    pub(crate) fn forget(&mut self, pos: u64) {
        let n = (pos.saturating_sub(self.base) as usize).min(self.data.len());
        if n > 1 << 18 {
            self.data.drain(..n);
            self.base += n as u64;
        }
    }

    /// The samples `from..from + n`; empty when they are not all there.
    pub(crate) fn get(&self, from: i64, n: usize) -> &[f32] {
        let Ok(at) = usize::try_from(from - self.base as i64) else {
            return &[];
        };
        self.data.get(at..at + n).unwrap_or(&[])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn angle_in_turns() {
        for k in -499..=499 {
            let t = k as f64 / 1000.0;
            let (y, x) = (TAU * t).sin_cos();
            let got = f64::from(turns(3.0 * x as f32, 3.0 * y as f32));
            assert!((got - t).abs() < 2e-6, "{t}: {got}");
        }
    }

    #[test]
    fn low_pass_shape() {
        let h = low_pass(97, 0.27);
        let gain = |f: f64| {
            let (mut re, mut im) = (0.0, 0.0);
            for (i, v) in h.iter().enumerate() {
                re += v * (TAU * f * i as f64).cos();
                im += v * (TAU * f * i as f64).sin();
            }
            20.0 * re.hypot(im).log10()
        };
        assert!(gain(0.23).abs() < 0.1);
        assert!((gain(0.27) + 6.0).abs() < 0.2);
        assert!(gain(0.31) < -60.0);
    }
}
