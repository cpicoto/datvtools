// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! I/Q samples -> channel filter -> FM discriminator.

use crate::dsp::{low_pass, symmetric_fir, turns};

const BLOCK: usize = 4096;
const TAPS: usize = 41;

/// Takes the radio's DC offset out, moves the channel to the middle, filters it and turns it into
/// its instantaneous frequency in MHz.
pub(crate) struct FmFrontEnd {
    rate_mhz: f32,
    dc: DcOffset,
    /// Oscillator that moves the channel to 0 Hz: phase and step in turns.
    phase: f64,
    step: f64,
    half: Vec<f32>,
    /// The last `TAPS - 1` samples, then the block being filtered.
    re: Vec<f32>,
    im: Vec<f32>,
    last: (f32, f32),
}

impl FmFrontEnd {
    /// `offset_hz`: how far the channel is below the radio's tuning.
    pub(crate) fn new(rate_hz: f64, width_hz: f64, offset_hz: f64) -> Self {
        let mut s = Self {
            rate_mhz: (rate_hz / 1e6) as f32,
            dc: DcOffset::default(),
            phase: 0.0,
            step: offset_hz / rate_hz,
            half: Vec::new(),
            re: vec![0.0; TAPS - 1],
            im: vec![0.0; TAPS - 1],
            last: (1.0, 0.0),
        };
        s.set_width(rate_hz, width_hz);
        s
    }

    /// Another channel filter, from the next sample on. The delay stays the same.
    pub(crate) fn set_width(&mut self, rate_hz: f64, width_hz: f64) {
        // the -6 dB point a little outside the channel, but short of the band edge
        let cutoff = (width_hz / 2.0 / rate_hz + 0.02).min(0.46);
        let h = low_pass(TAPS, cutoff);
        self.half = h[..=TAPS / 2].iter().map(|&v| v as f32).collect();
    }

    /// Appends one frequency per sample to `out`.
    pub(crate) fn process(&mut self, iq: &[(f32, f32)], out: &mut Vec<f32>) {
        for block in iq.chunks(BLOCK) {
            self.block(block, out);
        }
    }

    fn block(&mut self, iq: &[(f32, f32)], out: &mut Vec<f32>) {
        let n = iq.len();
        let keep = TAPS - 1;
        let (dr, di) = self.dc.update(iq);
        self.re.truncate(keep);
        self.im.truncate(keep);
        if self.step == 0.0 {
            self.re.extend(iq.iter().map(|v| v.0 - dr));
            self.im.extend(iq.iter().map(|v| v.1 - di));
        } else {
            for v in iq {
                let (s, c) = (self.phase * std::f64::consts::TAU).sin_cos();
                let (s, c) = (s as f32, c as f32);
                let (x, y) = (v.0 - dr, v.1 - di);
                self.re.push(x * c - y * s);
                self.im.push(x * s + y * c);
                self.phase = (self.phase + self.step).fract();
            }
        }
        let (mut fr, mut fi) = ([0.0f32; BLOCK], [0.0f32; BLOCK]);
        symmetric_fir(&self.half, &self.re, &mut fr[..n]);
        symmetric_fir(&self.half, &self.im, &mut fi[..n]);
        let start = out.len();
        out.resize(start + n, 0.0);
        let o = &mut out[start..];
        let scale = self.rate_mhz;
        let (lr, li) = self.last;
        o[0] = scale * turns(fr[0] * lr + fi[0] * li, fi[0] * lr - fr[0] * li);
        let (a, b) = (&fr[..n], &fi[..n]);
        for (((o, r), i), (pr, pi)) in o[1..]
            .iter_mut()
            .zip(&a[1..])
            .zip(&b[1..])
            .zip(a.iter().zip(b))
        {
            *o = scale * turns(r * pr + i * pi, i * pr - r * pi);
        }
        self.last = (fr[n - 1], fi[n - 1]);
        self.re.copy_within(n.., 0);
        self.im.copy_within(n.., 0);
    }
}

/// The radio's DC offset. An FM signal has a constant level, so its samples lie on a circle; the
/// circle's middle is the offset. (Their mean is not: a carrier that stays near one frequency
/// for a while has one too.)
#[derive(Default)]
struct DcOffset {
    /// Sums over the samples looked at: 1, x, y, xx, xy, yy, x zz, y zz, zz (zz = xx + yy).
    sums: [f64; 9],
    seen: usize,
    value: (f64, f64),
}

impl DcOffset {
    const SAMPLES: usize = 1 << 21;

    fn update(&mut self, iq: &[(f32, f32)]) -> (f32, f32) {
        for v in iq.iter().step_by(61) {
            let (x, y) = (f64::from(v.0), f64::from(v.1));
            let zz = x * x + y * y;
            if !zz.is_finite() {
                continue;
            }
            for (s, a) in
                self.sums
                    .iter_mut()
                    .zip([1.0, x, y, x * x, x * y, y * y, x * zz, y * zz, zz])
            {
                *s += a;
            }
        }
        self.seen += iq.len();
        if self.seen >= Self::SAMPLES {
            self.fit();
            self.sums = [0.0; 9];
            self.seen = 0;
        }
        (self.value.0 as f32, self.value.1 as f32)
    }

    /// Least squares for zz = 2 a x + 2 b y + c.
    fn fit(&mut self) {
        let n = self.sums[0].max(1.0);
        let m = self.sums.map(|s| s / n);
        let (xx, xy, yy) = (m[3] - m[1] * m[1], m[4] - m[1] * m[2], m[5] - m[2] * m[2]);
        let (xz, yz) = (m[6] - m[1] * m[8], m[7] - m[2] * m[8]);
        let det = xx * yy - xy * xy;
        // samples on a short arc do not say where the middle is
        if det <= 0.02 * m[8] * m[8] {
            return;
        }
        let a = (xz * yy - yz * xy) / det / 2.0;
        let b = (yz * xx - xz * xy) / det / 2.0;
        if a.hypot(b) < 0.5 * m[8].sqrt() {
            self.value.0 += 0.5 * (a - self.value.0);
            self.value.1 += 0.5 * (b - self.value.1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A carrier `f` MHz from the middle, for each of the offsets the radio may be tuned to.
    #[test]
    fn measures_the_frequency() {
        for (f, offset) in [(0.0, 0.0), (3.0, 0.0), (-5.0, 0.0), (2.0, 1.0)] {
            let mut fe = FmFrontEnd::new(20e6, 17e6, offset * 1e6);
            let iq: Vec<_> = (0..10_000)
                .map(|n| {
                    let p = std::f64::consts::TAU * (f - offset) / 20.0 * n as f64;
                    (p.cos() as f32, p.sin() as f32)
                })
                .collect();
            let mut out = Vec::new();
            fe.process(&iq, &mut out);
            assert_eq!(out.len(), iq.len());
            for v in &out[100..] {
                assert!((f64::from(*v) - f).abs() < 1e-3, "{f}: {v}");
            }
        }
    }

    #[test]
    fn finds_the_dc_offset_of_an_fm_signal() {
        let mut dc = DcOffset::default();
        let mut phase = 0.0f64;
        let iq: Vec<_> = (0..1 << 16)
            .map(|n| {
                phase += 0.4 + 0.5 * (n as f64 * 0.01).sin();
                (
                    (0.5 * phase.cos() + 0.05) as f32,
                    (0.5 * phase.sin() - 0.03) as f32,
                )
            })
            .collect();
        for _ in 0..32 * 12 {
            dc.update(&iq);
        }
        assert!((dc.value.0 - 0.05).abs() < 1e-3, "{:?}", dc.value);
        assert!((dc.value.1 + 0.03).abs() < 1e-3, "{:?}", dc.value);
    }
}
