// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto
// Part of datvrepeater.

//! A front end from any radio rate to the native rate of a DVB-T2 channel: mixer, half-band
//! style decimation stages (those of `datv-dvbt`), then a polyphase windowed-sinc resampler for
//! the ratio that is left. Needed for 1.7 MHz channels, whose native rate (131/71 Msps) is no
//! whole fraction of a rate the HackRF can make.

use datv_dvbt::frontend::{kaiser_lowpass, FirDecimator};
use rustfft::num_complex::{Complex32 as C32, Complex64 as C64};

/// Arbitrary-ratio resampler (windowed sinc, `TAPS` taps at the input rate, interpolated
/// between `PHASES` phases).
pub struct Resampler {
    step: f64,
    pos: f64,
    hist: Vec<C32>,
    taps: Vec<f32>,
}

const TAPS: usize = 96;
const PHASES: usize = 256;

impl Resampler {
    /// From `in_rate` to `out_rate`, passing everything below `cutoff_hz`.
    pub fn new(in_rate: f64, out_rate: f64, cutoff_hz: f64) -> Self {
        let fc = cutoff_hz / in_rate;
        let beta = 8.0f64;
        let i0 = |x: f64| {
            let (mut s, mut t) = (1.0f64, 1.0f64);
            for k in 1..60 {
                t *= x * x / 4.0 / (k * k) as f64;
                s += t;
            }
            s
        };
        let mut taps = vec![0f32; (PHASES + 1) * TAPS];
        for ph in 0..=PHASES {
            let frac = ph as f64 / PHASES as f64;
            let mut row = [0f64; TAPS];
            for (t, r) in row.iter_mut().enumerate() {
                // tap t multiplies sample idx - TAPS/2 + 1 + t; the output sits at idx + frac
                let x = (t as f64 - (TAPS / 2 - 1) as f64) - frac;
                let sinc = if x.abs() < 1e-12 {
                    2.0 * fc
                } else {
                    (std::f64::consts::TAU * fc * x).sin() / (std::f64::consts::PI * x)
                };
                let w = x / (TAPS as f64 / 2.0);
                *r = if w.abs() >= 1.0 {
                    0.0
                } else {
                    sinc * i0(beta * (1.0 - w * w).sqrt()) / i0(beta)
                };
            }
            let sum: f64 = row.iter().sum();
            for t in 0..TAPS {
                taps[ph * TAPS + t] = (row[t] / sum) as f32;
            }
        }
        Self {
            step: in_rate / out_rate,
            pos: TAPS as f64,
            hist: vec![C32::new(0.0, 0.0); TAPS],
            taps,
        }
    }

    pub fn process(&mut self, x: &[C32], out: &mut Vec<C32>) {
        self.hist.extend_from_slice(x);
        loop {
            let idx = self.pos.floor() as usize;
            if idx + TAPS / 2 >= self.hist.len() {
                break;
            }
            let f = (self.pos - idx as f64) * PHASES as f64;
            let ph = (f as usize).min(PHASES - 1);
            let a = (f - ph as f64) as f32;
            let (t0, t1) = (
                &self.taps[ph * TAPS..(ph + 1) * TAPS],
                &self.taps[(ph + 1) * TAPS..(ph + 2) * TAPS],
            );
            let w = &self.hist[idx + 1 - TAPS / 2..idx + 1 + TAPS / 2];
            let (mut re, mut im) = (0f32, 0f32);
            for t in 0..TAPS {
                let h = t0[t] + a * (t1[t] - t0[t]);
                re += w[t].re * h;
                im += w[t].im * h;
            }
            out.push(C32::new(re, im));
            self.pos += self.step;
        }
        let drop = (self.pos.floor() as usize)
            .saturating_sub(TAPS)
            .min(self.hist.len());
        self.hist.drain(..drop);
        self.pos -= drop as f64;
    }
}

/// Mixer, decimation by two while the rate stays above twice the output, then the resampler.
pub struct T2FrontEnd {
    rot: C64,
    step: C64,
    count: u32,
    shift: bool,
    stages: Vec<FirDecimator>,
    resampler: Resampler,
    tmp: Vec<C32>,
    tmp2: Vec<C32>,
}

impl T2FrontEnd {
    /// `half_bw_hz`: half the occupied bandwidth of the channel; `shift_hz` is added to every
    /// frequency (pass `+offset` when the radio is tuned `offset` above the channel).
    pub fn new(in_rate: f64, out_rate: f64, half_bw_hz: f64, shift_hz: f64) -> Self {
        let mut stages = Vec::new();
        let mut rate = in_rate;
        while rate / 2.0 >= 2.0 * out_rate {
            let fp = half_bw_hz / rate;
            let fs = (rate / 2.0 - half_bw_hz) / rate;
            stages.push(FirDecimator::new(kaiser_lowpass(fp, fs, 70.0), 2));
            rate /= 2.0;
        }
        let cutoff = (half_bw_hz * 1.06).min(out_rate * 0.49);
        let w = std::f64::consts::TAU * shift_hz / in_rate;
        Self {
            rot: C64::new(1.0, 0.0),
            step: C64::new(w.cos(), w.sin()),
            count: 0,
            shift: shift_hz != 0.0,
            stages,
            resampler: Resampler::new(rate, out_rate, cutoff),
            tmp: Vec::new(),
            tmp2: Vec::new(),
        }
    }

    /// Signed 8-bit interleaved I/Q in.
    pub fn process_i8(&mut self, iq: &[i8], out: &mut Vec<C32>) {
        self.tmp.clear();
        self.tmp.extend(
            iq.chunks_exact(2)
                .map(|p| C32::new(p[0] as f32 / 128.0, p[1] as f32 / 128.0)),
        );
        self.run(out);
    }

    /// Complex float samples in.
    pub fn process(&mut self, x: &[C32], out: &mut Vec<C32>) {
        self.tmp.clear();
        self.tmp.extend_from_slice(x);
        self.run(out);
    }

    fn run(&mut self, out: &mut Vec<C32>) {
        if self.shift {
            for v in self.tmp.iter_mut() {
                *v *= C32::new(self.rot.re as f32, self.rot.im as f32);
                self.rot *= self.step;
                self.count = self.count.wrapping_add(1);
                if self.count & 1023 == 0 {
                    self.rot /= self.rot.norm();
                }
            }
        }
        for st in self.stages.iter_mut() {
            self.tmp2.clear();
            st.process(&self.tmp, &mut self.tmp2);
            std::mem::swap(&mut self.tmp, &mut self.tmp2);
        }
        self.resampler.process(&self.tmp, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampler_keeps_a_tone() {
        let (fin, fout) = (4e6, 131e6 / 71.0);
        let mut r = Resampler::new(fin, fout, 0.85e6);
        let f = 0.3e6;
        let x: Vec<C32> = (0..40000)
            .map(|n| C32::from_polar(1.0, (std::f64::consts::TAU * f * n as f64 / fin) as f32))
            .collect();
        let mut y = Vec::new();
        r.process(&x, &mut y);
        assert!((y.len() as f64 - 40000.0 * fout / fin).abs() < 100.0);
        // the output is a tone at f: compare consecutive samples
        let want = C64::from_polar(1.0, std::f64::consts::TAU * f / fout);
        let mut err = 0f64;
        for w in y[200..y.len() - 200].windows(2) {
            let d = C64::new(w[1].re as f64, w[1].im as f64)
                - C64::new(w[0].re as f64, w[0].im as f64) * want;
            err = err.max(d.norm());
        }
        assert!(err < 1e-3, "{err}");
    }
}
