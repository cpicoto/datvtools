// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! The radio's samples at the rate the receiver works at.

use crate::dsp::{dot, sinc_window};
use crate::RATE_HZ;

/// Input samples in each output sample.
const TAPS: usize = 32;
/// The largest number of steps between two input samples.
const STEPS: usize = 128;

/// From any rate up to [`RATE_HZ`], in steps of a fraction that is exact for the radios' rates.
pub(crate) struct Resampler {
    /// Input samples per output sample, as `down / filters.len()`.
    down: usize,
    filters: Vec<Vec<f32>>,
    /// Place of the next output in the input kept, in steps.
    at: usize,
    re: Vec<f32>,
    im: Vec<f32>,
}

impl Resampler {
    /// `None` when there is nothing to do.
    pub(crate) fn new(rate_hz: f64) -> Option<Self> {
        let ratio = rate_hz / RATE_HZ;
        let error = |up: usize| (ratio * up as f64 - (ratio * up as f64).round()).abs() / up as f64;
        // the shortest of the fractions that are as good as exact, else the best one
        let up = (1..=STEPS)
            .find(|&up| error(up) < 1e-7 * ratio)
            .or_else(|| (1..=STEPS).min_by(|&a, &b| error(a).total_cmp(&error(b))))?;
        let down = ((ratio * up as f64).round() as usize).max(1);
        if up == down {
            return None;
        }
        let half = TAPS as f64 / 2.0;
        let filters = (0..up)
            .map(|k| {
                let h: Vec<f64> = (0..TAPS)
                    .map(|i| {
                        let x = i as f64 - (half - 1.0) - k as f64 / up as f64;
                        sinc_window(x, half, 0.5)
                    })
                    .collect();
                let sum: f64 = h.iter().sum();
                h.into_iter().map(|v| (v / sum) as f32).collect()
            })
            .collect();
        Some(Self {
            down,
            filters,
            at: 0,
            // the first output is on the first input
            re: vec![0.0; TAPS / 2 - 1],
            im: vec![0.0; TAPS / 2 - 1],
        })
    }

    pub(crate) fn process(&mut self, iq: &[(f32, f32)], out: &mut Vec<(f32, f32)>) {
        self.re.extend(iq.iter().map(|v| v.0));
        self.im.extend(iq.iter().map(|v| v.1));
        let up = self.filters.len();
        while self.at / up + TAPS <= self.re.len() {
            let (from, h) = (self.at / up, &self.filters[self.at % up]);
            let r = from..from + TAPS;
            out.push((dot(&self.re[r.clone()], h), dot(&self.im[r], h)));
            self.at += self.down;
        }
        let used = (self.at / up).min(self.re.len());
        self.re.drain(..used);
        self.im.drain(..used);
        self.at -= used * up;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    /// A tone keeps its frequency, level and time, at the rates the radios run at.
    #[test]
    fn a_tone_stays_as_it_is() {
        assert!(Resampler::new(RATE_HZ).is_none());
        for rate in [2.4e6, 9_142_857.0, 13_714_286.0, 128e6 / 7.0, 5e6 / 1.37] {
            let mut r = Resampler::new(rate).expect("another rate");
            let f = 0.4 * rate;
            let x: Vec<_> = (0..20_000)
                .map(|n| {
                    let (s, c) = (TAU * f * n as f64 / rate).sin_cos();
                    (c as f32, s as f32)
                })
                .collect();
            let mut out = Vec::new();
            for c in x.chunks(777) {
                r.process(c, &mut out);
            }
            let ratio = out.len() as f64 / x.len() as f64 * rate / RATE_HZ;
            assert!((ratio - 1.0).abs() < 0.002, "{rate}: {ratio}");
            // the step between two samples as it was made
            let step = r.down as f64 / r.filters.len() as f64;
            for (n, v) in out.iter().enumerate().skip(200) {
                let (s, c) = (TAU * 0.4 * n as f64 * step).sin_cos();
                let e = (f64::from(v.0) - c).hypot(f64::from(v.1) - s);
                assert!(e < 0.02, "{rate} at {n}: {e}");
            }
        }
    }
}
