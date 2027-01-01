// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto (datvrepeater)

//! Radio front end: from the radio's sample rate (an integer multiple of the channel's native
//! OFDM rate) to the native rate, with the tuning offset taken out.
//!
//! The radio is tuned `offset_hz` away from the channel so that its DC spike and its I/Q image
//! fall outside the channel; [`FrontEnd`] mixes the channel back to 0 Hz and decimates with a
//! cascade of Kaiser-windowed FIR filters, whose last stage removes the shifted DC spike.

use rustfft::num_complex::{Complex32 as C32, Complex64 as C64};

use crate::params::{carriers_k, native_rate_hz, MODE_8K};

fn bessel0(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0f64, 1.0f64);
    let q = x * x / 4.0;
    for k in 1..50 {
        term *= q / (k as f64 * k as f64);
        sum += term;
    }
    sum
}

/// Lowpass taps (unity DC gain): passband edge `fp`, stopband edge `fs_stop` (both as a fraction
/// of the sample rate), `atten_db` stopband attenuation.
pub fn kaiser_lowpass(fp: f64, fs_stop: f64, atten_db: f64) -> Vec<f32> {
    let df = (fs_stop - fp).max(1e-4);
    let fc = 0.5 * (fp + fs_stop);
    let beta = if atten_db > 50.0 {
        0.1102 * (atten_db - 8.7)
    } else if atten_db >= 21.0 {
        0.5842 * (atten_db - 21.0).powf(0.4) + 0.07886 * (atten_db - 21.0)
    } else {
        0.0
    };
    let mut n = ((atten_db - 8.0) / (2.285 * 2.0 * std::f64::consts::PI * df)).ceil() as usize + 1;
    if n.is_multiple_of(2) {
        n += 1;
    }
    let m = (n - 1) as f64 / 2.0;
    let mut h: Vec<f64> = (0..n)
        .map(|i| {
            let x = i as f64 - m;
            let sinc = if x.abs() < 1e-12 {
                2.0 * fc
            } else {
                (2.0 * std::f64::consts::PI * fc * x).sin() / (std::f64::consts::PI * x)
            };
            let r = x / m.max(1.0);
            sinc * bessel0(beta * (1.0 - r * r).max(0.0).sqrt()) / bessel0(beta)
        })
        .collect();
    let s: f64 = h.iter().sum();
    h.iter_mut().for_each(|v| *v /= s);
    h.into_iter().map(|v| v as f32).collect()
}

/// FIR decimator by an integer factor (computes only the kept outputs).
pub struct FirDecimator {
    taps: Vec<f32>,
    factor: usize,
    hist: Vec<C32>,
    phase: usize,
}

impl FirDecimator {
    /// New decimator.
    pub fn new(taps: Vec<f32>, factor: usize) -> Self {
        let l = taps.len();
        Self {
            taps,
            factor: factor.max(1),
            hist: vec![C32::new(0.0, 0.0); l.saturating_sub(1)],
            phase: 0,
        }
    }

    /// Filters `input`, appending the decimated output to `out`.
    pub fn process(&mut self, input: &[C32], out: &mut Vec<C32>) {
        let l = self.taps.len();
        let keep = l - 1;
        self.hist.extend_from_slice(input);
        let total = self.hist.len();
        let mut i = self.phase;
        // output at the newest sample position keep + i (window hist[i ..= i + keep])
        while i + keep < total {
            let w = &self.hist[i..i + l];
            let (mut re, mut im) = (0.0f32, 0.0f32);
            for (x, &t) in w.iter().zip(self.taps.iter()) {
                re += x.re * t;
                im += x.im * t;
            }
            out.push(C32::new(re, im));
            i += self.factor;
        }
        let consumed = total - keep;
        self.phase = i - consumed;
        self.hist.drain(..consumed);
    }
}

/// Mixer + decimation chain from the radio rate to the native rate of a channel.
pub struct FrontEnd {
    in_rate: f64,
    out_rate: f64,
    shift_hz: f64,
    rot: C64,
    step: C64,
    count: u32,
    stages: Vec<FirDecimator>,
    tmp: Vec<C32>,
    tmp2: Vec<C32>,
}

impl FrontEnd {
    /// `decimation` = radio rate / native rate; `shift_hz` is added to every frequency (pass
    /// `+offset` when the radio is tuned `offset` above the channel: the channel then sits at
    /// `-offset` and moves to 0 Hz).
    pub fn new(bandwidth_mhz: f64, decimation: usize, shift_hz: f64) -> Self {
        let out_rate = native_rate_hz(bandwidth_mhz);
        let d = decimation.max(1);
        let in_rate = out_rate * d as f64;
        // the channel occupies K carriers of the 8K mode's spacing (the widest of the modes)
        let half_bw = carriers_k(MODE_8K) as f64 * out_rate / 8192.0 / 2.0;
        let mut stages = Vec::new();
        let mut rate = in_rate;
        let mut left = d;
        while left > 2 && left.is_multiple_of(2) {
            // wide-transition half-rate stage: only what folds onto the channel must go
            let fp = half_bw / rate;
            let fs = (rate / 2.0 - half_bw) / rate;
            stages.push(FirDecimator::new(kaiser_lowpass(fp, fs, 70.0), 2));
            rate /= 2.0;
            left /= 2;
        }
        // last stage: stop from the edge of the first alias onwards (also removes the DC spike)
        let fp = half_bw / rate;
        let fs = (rate / left as f64 - half_bw) / rate;
        stages.push(FirDecimator::new(kaiser_lowpass(fp, fs, 65.0), left));
        let w = 2.0 * std::f64::consts::PI * shift_hz / in_rate;
        Self {
            in_rate,
            out_rate,
            shift_hz,
            rot: C64::new(1.0, 0.0),
            step: C64::new(w.cos(), w.sin()),
            count: 0,
            stages,
            tmp: Vec::new(),
            tmp2: Vec::new(),
        }
    }

    /// Radio sample rate this chain expects.
    pub fn input_rate(&self) -> f64 {
        self.in_rate
    }

    /// Output (native) rate.
    pub fn output_rate(&self) -> f64 {
        self.out_rate
    }

    /// Frequency shift applied (Hz).
    pub fn shift_hz(&self) -> f64 {
        self.shift_hz
    }

    /// Signed 8-bit interleaved I/Q (HackRF format) in, native-rate samples appended to `out`.
    pub fn process_i8(&mut self, iq: &[i8], out: &mut Vec<C32>) {
        self.tmp.clear();
        self.tmp.extend(
            iq.chunks_exact(2)
                .map(|p| C32::new(p[0] as f32 * (1.0 / 128.0), p[1] as f32 * (1.0 / 128.0))),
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
        if self.shift_hz != 0.0 {
            for v in self.tmp.iter_mut() {
                *v *= C32::new(self.rot.re as f32, self.rot.im as f32);
                self.rot *= self.step;
                self.count = self.count.wrapping_add(1);
                if self.count & 1023 == 0 {
                    self.rot /= self.rot.norm();
                }
            }
        }
        let n = self.stages.len();
        for i in 0..n {
            self.tmp2.clear();
            let (a, b) = (&self.tmp, &mut self.tmp2);
            if i + 1 == n {
                self.stages[i].process(a, out);
            } else {
                self.stages[i].process(a, b);
                std::mem::swap(&mut self.tmp, &mut self.tmp2);
            }
        }
    }
}

/// Integer factor between the radio rate and the native rate that puts the radio at 8 Msps or
/// more (the HackRF's recommended minimum).
pub fn decimation_for(bandwidth_mhz: f64, min_radio_rate: f64) -> usize {
    let native = native_rate_hz(bandwidth_mhz);
    ((min_radio_rate / native).ceil() as usize).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimator_keeps_a_tone_and_drops_dc() {
        // 2 MHz channel, radio at 4x; a tone 300 kHz above the channel centre, radio tuned
        // 1.75 MHz above the channel, so the tone sits at -1.45 MHz plus a DC spike
        let mut fe = FrontEnd::new(2.0, 4, 1.75e6);
        let fs = fe.input_rate();
        let x: Vec<C32> = (0..200_000)
            .map(|i| {
                let a = 2.0 * std::f64::consts::PI * (-1.45e6) * i as f64 / fs;
                C32::new(a.cos() as f32, a.sin() as f32) + C32::new(0.5, 0.0)
            })
            .collect();
        let mut out = Vec::new();
        fe.process(&x, &mut out);
        assert!((out.len() as i64 - 50_000).abs() < 10);
        let tail = &out[5000..];
        let p: f32 = tail.iter().map(|v| v.norm_sqr()).sum::<f32>() / tail.len() as f32;
        assert!((p - 1.0).abs() < 0.05, "tone power {p}");
        // tone at +300 kHz: phase step 2 pi 0.3e6 / fs_out
        let fo = fe.output_rate();
        let mut acc = C64::new(0.0, 0.0);
        for w in tail.windows(2) {
            let z = w[1] * w[0].conj();
            acc += C64::new(z.re as f64, z.im as f64);
        }
        let f = acc.arg() / (2.0 * std::f64::consts::PI) * fo;
        assert!((f - 0.3e6).abs() < 2e3, "{f}");
    }

    /// A tone `f` native rates from the channel, through the whole front end: its level in dB.
    fn level_db(bw: f64, decimation: usize, f: f64) -> f64 {
        let mut fe = FrontEnd::new(bw, decimation, 0.0);
        let w = std::f64::consts::TAU * f / decimation as f64;
        let x: Vec<C32> = (0..decimation * 400)
            .map(|i| {
                let a = w * i as f64;
                C32::new(a.cos() as f32, a.sin() as f32)
            })
            .collect();
        let mut out = Vec::new();
        fe.process(&x, &mut out);
        let tail = &out[200..];
        let p = tail.iter().map(|v| f64::from(v.norm_sqr())).sum::<f64>() / tail.len() as f64;
        10.0 * p.log10()
    }

    #[test]
    fn neighbours_do_not_fold_onto_the_channel() {
        // the decimations of the HackRF and of the RTL-SDR (2.4 Msps); 25, 105 and 21 are left
        // for the last stage at 1600, 420 and 168 or 84
        for (bw, d) in [
            (0.005, 1600),
            (0.005, 420),
            (0.0125, 640),
            (0.0125, 168),
            (0.025, 84),
            (0.05, 42),
            (0.0625, 128),
            (2.0, 4),
            (1.0, 7),
        ] {
            for f in [0.0, 0.2, -0.41] {
                let l = level_db(bw, d, f);
                assert!(l.abs() < 0.1, "{bw} MHz / {d}: {l:.1} dB at {f}");
            }
            // what folds onto the channel: within 0.416 of a multiple of the native rate
            for f in [0.59f64, -0.6, 0.75, 1.0, -1.3, 1.4, 1.6, 3.0] {
                if f.abs() < d as f64 / 2.0 {
                    let l = level_db(bw, d, f);
                    assert!(l < -60.0, "{bw} MHz / {d}: {l:.1} dB at {f}");
                }
            }
        }
    }
}
