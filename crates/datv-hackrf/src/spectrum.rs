// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto (datvrepeater)

//! Spectrum of the whole radio input (what the HackRF receives, before the channel filter), for
//! the spectrum analyzer views: Hann-windowed FFTs, power-averaged, in dBFS per bin.

use std::ops::Range;
use std::sync::Arc;

use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use serde::Serialize;

/// FFT length of the published spectrum.
const N: usize = 1024;
/// FFTs per second the analyzer takes (a fraction of the input; the rest is skipped).
const FRAMES_PER_SEC: f64 = 200.0;

/// One averaged spectrum.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Spectrum {
    /// Frequency of the middle bin (MHz): the radio's tuning, or the middle of a view.
    pub center_mhz: f64,
    /// Width covered by the bins (MHz): the sample rate, or the view.
    pub span_mhz: f64,
    /// The received channel (centre and width, MHz), for a marker.
    pub channel_mhz: f64,
    pub channel_bw_mhz: f64,
    /// Power per bin in dBFS, lowest frequency first (a full-scale sine in one bin is 0).
    pub bins_db: Vec<f32>,
}

/// Collects FFT frames from the radio samples and averages them.
pub struct SpectrumAnalyzer {
    /// FFT length.
    n: usize,
    fft: Arc<dyn Fft<f32>>,
    win: Vec<f32>,
    frame: Vec<Complex32>,
    acc: Vec<f64>,
    frames: u32,
    /// Samples to skip before the next frame starts.
    skip: usize,
    hop: usize,
    /// Divides |X|^2 so that a full-scale (127) sine gives 0 dB in its bin.
    norm: f64,
    center_mhz: f64,
    span_mhz: f64,
    channel_mhz: f64,
    channel_bw_mhz: f64,
    /// The FFT bins (lowest frequency first) that are published.
    shown: Range<usize>,
}

/// The longest FFT [`SpectrumAnalyzer::with_view`] takes (4.5 ms at 3.6 Msps).
const MAX_N: usize = 16_384;

/// Where `from` and `to` (MHz) are in the band, as fractions of it.
fn fractions(rate_hz: f64, center_mhz: f64, from: f64, to: f64) -> (f64, f64) {
    let span_mhz = rate_hz / 1e6;
    let low = center_mhz - span_mhz / 2.0;
    let at = |f: f64| ((f - low) / span_mhz).clamp(0.0, 1.0);
    (at(from), at(to))
}

impl SpectrumAnalyzer {
    /// `rate_hz`: radio sample rate; `center_mhz`: radio tuning; the channel is for the marker.
    pub fn new(rate_hz: f64, center_mhz: f64, channel_mhz: f64, channel_bw_mhz: f64) -> Self {
        let hop = (rate_hz / FRAMES_PER_SEC) as usize;
        Self::with_frames(N, hop, rate_hz, center_mhz, channel_mhz, channel_bw_mhz)
    }

    /// The same, but only the frequencies `view` (from, to; MHz) are published, as far as the radio
    /// takes them in (no spectrum when it takes in none of them), in 1024 bins or more: the FFT is as much longer as the view is narrower.
    pub fn with_view(
        rate_hz: f64,
        center_mhz: f64,
        channel_mhz: f64,
        channel_bw_mhz: f64,
        view: Option<(f64, f64)>,
    ) -> Self {
        let Some((from, to)) = view else {
            return Self::new(rate_hz, center_mhz, channel_mhz, channel_bw_mhz);
        };
        let (a, b) = fractions(rate_hz, center_mhz, from, to);
        let mut n = N;
        while n < MAX_N && (b - a) * (n as f64) < N as f64 {
            n *= 2;
        }
        let hop = (rate_hz / FRAMES_PER_SEC) as usize;
        Self::with_frames(n, hop, rate_hz, center_mhz, channel_mhz, channel_bw_mhz)
            .showing(from, to)
    }

    /// Publishes only the frequencies `from` to `to` (MHz).
    pub(crate) fn showing(mut self, from: f64, to: f64) -> Self {
        let (a, b) = fractions(self.span_mhz * 1e6, self.center_mhz, from, to);
        // whole pairs of bins, so that the middle of the view is a bin as `center_mhz` says
        let pairs = |x: f64| x * self.n as f64 / 2.0;
        let first = 2 * (pairs(a) + 1e-6).floor() as usize;
        let last = 2 * (pairs(b) - 1e-6).ceil() as usize;
        self.shown = first..last.max(first);
        self
    }

    /// FFTs of `n` samples, one every `hop` samples (at least `n`).
    pub(crate) fn with_frames(
        n: usize,
        hop: usize,
        rate_hz: f64,
        center_mhz: f64,
        channel_mhz: f64,
        channel_bw_mhz: f64,
    ) -> Self {
        let fft = FftPlanner::new().plan_fft_forward(n);
        let win: Vec<f32> = (0..n)
            .map(|i| {
                let x = std::f64::consts::PI * 2.0 * i as f64 / n as f64;
                (0.5 - 0.5 * x.cos()) as f32
            })
            .collect();
        let gain: f64 = win.iter().map(|&w| f64::from(w)).sum();
        // a sine of amplitude 127 on I and Q (|z| = 127 * sqrt 2 / sqrt 2 per component):
        // peak bin |X| = 127 * sum(w)
        let norm = (127.0 * gain).powi(2);
        Self {
            n,
            fft,
            win,
            frame: Vec::with_capacity(n),
            acc: vec![0.0; n],
            frames: 0,
            skip: 0,
            hop: hop.max(n),
            norm,
            center_mhz,
            span_mhz: rate_hz / 1e6,
            channel_mhz,
            channel_bw_mhz,
            shown: 0..n,
        }
    }

    /// Signed 8-bit interleaved I/Q, as the HackRF sends it.
    pub fn feed_i8(&mut self, iq: &[i8]) {
        let mut i = 0;
        let n = iq.len() / 2;
        while i < n {
            if self.skip > 0 {
                let s = self.skip.min(n - i);
                self.skip -= s;
                i += s;
                continue;
            }
            let take = (self.n - self.frame.len()).min(n - i);
            self.frame.extend(
                (i..i + take)
                    .map(|k| Complex32::new(f32::from(iq[2 * k]), f32::from(iq[2 * k + 1]))),
            );
            i += take;
            if self.frame.len() == self.n {
                self.transform();
            }
        }
    }

    /// Complex samples (cf32 recordings), scaled so that 1.0 is full scale.
    pub fn feed_f32(&mut self, x: &[Complex32]) {
        let mut i = 0;
        while i < x.len() {
            if self.skip > 0 {
                let s = self.skip.min(x.len() - i);
                self.skip -= s;
                i += s;
                continue;
            }
            let take = (self.n - self.frame.len()).min(x.len() - i);
            self.frame.extend(x[i..i + take].iter().map(|v| v * 127.0));
            i += take;
            if self.frame.len() == self.n {
                self.transform();
            }
        }
    }

    fn transform(&mut self) {
        for (v, &w) in self.frame.iter_mut().zip(&self.win) {
            *v *= w;
        }
        self.fft.process(&mut self.frame);
        for (a, v) in self.acc.iter_mut().zip(&self.frame) {
            *a += f64::from(v.norm_sqr());
        }
        self.frames += 1;
        self.frame.clear();
        self.skip = self.hop - self.n;
    }

    /// Sample rate (Hz) and tuning (MHz).
    pub(crate) fn band(&self) -> (f64, f64) {
        (self.span_mhz * 1e6, self.center_mhz)
    }

    /// FFTs taken since the last [`take`](Self::take).
    pub(crate) fn frames(&self) -> u32 {
        self.frames
    }

    /// The average since the last call, or `None` when no frame was taken or nothing is shown.
    pub fn take(&mut self) -> Option<Spectrum> {
        if self.frames == 0 || self.shown.is_empty() {
            return None;
        }
        let k = 1.0 / (f64::from(self.frames) * self.norm);
        // FFT order is 0..+fs/2, -fs/2..0: rotate so the lowest frequency comes first
        let n = self.n;
        let bins_db: Vec<f32> = self
            .shown
            .clone()
            .map(|j| {
                let p = self.acc[(j + n / 2) % n] * k;
                ((10.0 * p.max(1e-14).log10()) * 10.0).round() as f32 / 10.0
            })
            .collect();
        self.acc.iter_mut().for_each(|a| *a = 0.0);
        self.frames = 0;
        let step = self.span_mhz / n as f64;
        Some(Spectrum {
            center_mhz: self.center_mhz
                + ((self.shown.start + self.shown.end) as f64 / 2.0 - n as f64 / 2.0) * step,
            span_mhz: self.shown.len() as f64 * step,
            channel_mhz: self.channel_mhz,
            channel_bw_mhz: self.channel_bw_mhz,
            bins_db,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tone_lands_in_the_right_bin_at_the_right_level() {
        let rate = 9_142_857.0;
        let mut sa = SpectrumAnalyzer::new(rate, 437.0, 435.25, 2.0);
        // a tone 1 MHz below the centre, amplitude 64 (about -6 dBFS)
        let f = -1.0e6;
        let iq: Vec<i8> = (0..400_000)
            .flat_map(|n| {
                let a = 2.0 * std::f64::consts::PI * f * n as f64 / rate;
                [
                    (64.0 * a.cos()).round() as i8,
                    (64.0 * a.sin()).round() as i8,
                ]
            })
            .collect();
        sa.feed_i8(&iq);
        let s = sa.take().expect("frames");
        assert_eq!(s.bins_db.len(), N);
        let (peak, &db) = s
            .bins_db
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .expect("bins");
        let want = (N as f64 / 2.0 + f / rate * N as f64).round() as usize;
        assert!(
            (peak as i64 - want as i64).abs() <= 1,
            "peak {peak}, want {want}"
        );
        assert!((db - (-6.0)).abs() < 1.0, "{db} dB");
        // the noise floor of 8-bit quantisation is far below
        assert!(s.bins_db[N / 4] < -50.0, "{}", s.bins_db[N / 4]);
        assert!(sa.take().is_none());
    }

    /// A view publishes its own frequencies only, on a finer grid, at the same level.
    #[test]
    fn a_view_is_cut_out_and_finer() {
        let rate = 64e6 / 7.0;
        let tone_mhz = 436.4;
        let iq: Vec<i8> = (0..400_000)
            .flat_map(|n| {
                let a = std::f64::consts::TAU * (tone_mhz - 439.5) * 1e6 * n as f64 / rate;
                [
                    (64.0 * a.cos()).round() as i8,
                    (64.0 * a.sin()).round() as i8,
                ]
            })
            .collect();
        let of = |view| {
            let mut sa = SpectrumAnalyzer::with_view(rate, 439.5, 437.75, 2.0, view);
            sa.feed_i8(&iq);
            sa.take()
        };
        assert_eq!(of(None).expect("frames").bins_db.len(), N);
        // the second one reaches past the band, which ends at 434.93
        for (view, low, high) in [
            ((436.0, 440.0), 436.0, 440.0),
            ((430.0, 438.0), 439.5 - rate / 2e6, 438.0),
        ] {
            let s = of(Some(view)).expect("frames");
            let n = s.bins_db.len();
            assert!((N..=2 * N + 2).contains(&n), "{n}");
            let step = s.span_mhz / n as f64;
            assert!((s.center_mhz - s.span_mhz / 2.0 - low).abs() <= 2.0 * step);
            assert!((s.center_mhz + s.span_mhz / 2.0 - high).abs() <= 2.0 * step);
            let (peak, db) = s
                .bins_db
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.total_cmp(b.1))
                .expect("bins");
            let at = s.center_mhz + (peak as f64 - n as f64 / 2.0) * step;
            assert!((at - tone_mhz).abs() <= step, "{at}");
            assert!((db + 6.0).abs() < 1.5, "{db}");
        }
        // nothing of it in the band
        assert_eq!(of(Some((500.0, 501.0))), None);
        assert_eq!(of(Some((400.0, 401.0))), None);
    }
}
