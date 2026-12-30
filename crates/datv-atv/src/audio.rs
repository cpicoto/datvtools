// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! The sound: an FM subcarrier above the picture, 4.5, 6.0 or 6.5 MHz on the IC-905; or
//! that of AM television, 4.5, 5.5, 6.0 or 6.5 MHz above the picture's.

use std::f64::consts::TAU;

use crate::dsp::{dot, low_pass, turns};
use crate::{Sound, RATE_HZ};

/// Rate of the subcarrier after its filter.
const IF_HZ: f64 = 400e3;
/// Width of the subcarrier's filter. Room for a deviation of 75 kHz with sound up to 15 kHz; more
/// would only let noise in, which clicks.
const IF_WIDTH_HZ: f64 = 200e3;
const DECIMATION: usize = 50;
const IF_TAPS: usize = 600;
/// 400 kHz to 48 kHz: 25 / 3.
const AUDIO_TAPS: usize = 200;
/// How long one look at a subcarrier takes, in IF samples (50 ms).
const LOOK: usize = 20_000;
/// Level variance over squared mean: 0.27 for noise, near 0 for a carrier.
const PRESENT: f64 = 0.17;
const GONE: f64 = 0.22;
/// A subcarrier moves the picture carrier by more than this (MHz); less is no signal at all.
const LEAST: f64 = 1e-3;

pub(crate) struct AudioDecoder {
    sound: Sound,
    carriers: Vec<Subcarrier>,
    /// The one being heard.
    active: Option<usize>,
    /// Bad looks in a row.
    bad: u32,
    /// Input not yet used, `IF_TAPS` samples from the next output on.
    input: Vec<f32>,
    gain: f32,
    deemphasis: f32,
    high_pass: f32,
    /// Demodulated sound at 400 kHz, with the place of the next output in thirds of a sample.
    demodulated: Vec<f32>,
    third: usize,
    filters: [Vec<f32>; 3],
    /// The sound before the de-emphasis (kHz), without the noise above it, and its size in this look.
    plain: f32,
    sizes: Vec<f32>,
    /// Peak deviation in the last look (kHz).
    deviation_khz: f32,
}

struct Subcarrier {
    mhz: f64,
    taps: (Vec<f32>, Vec<f32>),
    phase: f64,
    last: (f32, f32),
    sum: f64,
    squares: f64,
    n: usize,
    flatness: f64,
}

impl Subcarrier {
    fn new(mhz: f64) -> Self {
        let h = low_pass(IF_TAPS, IF_WIDTH_HZ / 2.0 / RATE_HZ);
        let w = TAU * mhz * 1e6 / RATE_HZ;
        let part = |f: fn(f64) -> f64| {
            h.iter()
                .enumerate()
                .map(|(i, v)| (v * f(w * i as f64)) as f32)
                .collect()
        };
        Self {
            mhz,
            taps: (part(f64::cos), part(|p| -p.sin())),
            phase: 0.0,
            last: (1.0, 0.0),
            sum: 0.0,
            squares: 0.0,
            n: 0,
            flatness: 1.0,
        }
    }

    /// The subcarrier's frequency offset in kHz at one IF sample.
    fn sample(&mut self, x: &[f32]) -> f32 {
        let (r, i) = (dot(x, &self.taps.0), dot(x, &self.taps.1));
        let (s, c) = (self.phase * TAU).sin_cos();
        let (s, c) = (s as f32, c as f32);
        // the filter's oscillator starts at 0 every time: turn it to where it should be
        self.phase = (self.phase - self.mhz * 1e6 / IF_HZ).fract();
        let z = (r * c - i * s, r * s + i * c);
        let (lr, li) = self.last;
        self.last = z;
        let level = f64::from(z.0.hypot(z.1));
        self.sum += level;
        self.squares += level * level;
        self.n += 1;
        (IF_HZ / 1e3) as f32 * turns(z.0 * lr + z.1 * li, z.1 * lr - z.0 * li)
    }

    fn look(&mut self) {
        let n = self.n.max(1) as f64;
        let mean = self.sum / n;
        self.flatness = if mean > LEAST {
            (self.squares / n - mean * mean) / (mean * mean)
        } else {
            1.0
        };
        (self.sum, self.squares, self.n) = (0.0, 0.0, 0);
    }
}

impl AudioDecoder {
    /// `usual`: where to look for it (MHz) when it is not given; `highest`: how far the signal
    /// goes.
    pub(crate) fn new(sound: Sound, usual: &[f64], highest: f64) -> Self {
        let mut carriers = match sound {
            Sound::Auto => usual.to_vec(),
            Sound::Mhz(f) => vec![f],
            Sound::Off => vec![],
        };
        carriers.retain(|f| *f <= highest);
        // three filters, for outputs 0, 1/3 and 2/3 of a sample after an input
        let half = AUDIO_TAPS as f64 / 2.0;
        let filters = [0, 1, 2].map(|k| {
            let mut h: Vec<f64> = (0..AUDIO_TAPS)
                .map(|i| {
                    let x = i as f64 - half - k as f64 / 3.0;
                    crate::dsp::sinc_window(x, half, 18e3 / IF_HZ)
                })
                .collect();
            let sum: f64 = h.iter().sum();
            h.iter_mut().for_each(|v| *v /= sum);
            h.into_iter().map(|v| v as f32).collect()
        });
        Self {
            sound,
            carriers: carriers.into_iter().map(Subcarrier::new).collect(),
            active: None,
            bad: 0,
            // so that the first output is in the middle of the filters
            input: vec![0.0; IF_TAPS / 2],
            gain: 0.0,
            deemphasis: 0.0,
            high_pass: 0.0,
            demodulated: vec![0.0; AUDIO_TAPS / 2],
            third: 0,
            filters,
            plain: 0.0,
            sizes: Vec::with_capacity(LOOK),
            deviation_khz: 0.0,
        }
    }

    /// The subcarrier being heard (MHz).
    pub(crate) fn subcarrier(&self) -> Option<f64> {
        self.active.map(|k| self.carriers[k].mhz)
    }

    pub(crate) fn deviation_khz(&self) -> f32 {
        self.deviation_khz
    }

    /// Takes the discriminator's output, appends 48 kHz samples (1.0 = full scale) to `out`:
    /// silence while there is no subcarrier. The n-th sample is `n / 48000` s after the first
    /// input sample. `pal`: the picture's colour is at 4.43 MHz, where the 4.5 MHz sound is.
    pub(crate) fn feed(&mut self, x: &[f32], pal: bool, out: &mut Vec<f32>) {
        self.input.extend_from_slice(x);
        let mut at = 0;
        while at + IF_TAPS <= self.input.len() {
            let v = self.if_sample(at, pal);
            self.demodulated.push(v);
            at += DECIMATION;
        }
        self.input.drain(..at);
        while self.third / 3 + AUDIO_TAPS <= self.demodulated.len() {
            let from = self.third / 3;
            let h = &self.filters[self.third % 3];
            out.push(dot(&self.demodulated[from..from + AUDIO_TAPS], h).clamp(-1.0, 1.0));
            self.third += 25;
        }
        let used = self.third / 3;
        if used > 4096 {
            self.demodulated.drain(..used);
            self.third -= used * 3;
        }
    }

    fn if_sample(&mut self, at: usize, pal: bool) -> f32 {
        let x = &self.input[at..at + IF_TAPS];
        let mut khz = 0.0;
        let mut looked = false;
        for (k, c) in self.carriers.iter_mut().enumerate() {
            if self.active.is_some_and(|a| a != k) {
                continue;
            }
            let v = c.sample(x);
            if self.active == Some(k) {
                khz = v;
            }
            if c.n >= LOOK {
                c.look();
                looked = true;
            }
        }
        if looked {
            self.choose(pal);
        }
        let Some(a) = self.active else {
            self.gain = 0.0;
            self.deemphasis = 0.0;
            self.plain = 0.0;
            return 0.0;
        };
        // the usual deviations, 25 kHz at 4.5 MHz and 50 kHz above, are half of full scale
        let ntsc_sound = self.carriers[a].mhz < 5.0;
        let (full, tau) = if ntsc_sound {
            (50.0, 75e-6)
        } else {
            (100.0, 50e-6)
        };
        // the subcarrier may be a little off its frequency: that is a constant, not sound
        self.high_pass += (khz - self.high_pass) * (TAU * 10.0 / IF_HZ) as f32;
        let v = khz - self.high_pass;
        self.deemphasis += (v - self.deemphasis) * (1.0 - (-1.0 / (tau * IF_HZ)).exp()) as f32;
        self.plain += (v - self.plain) * (1.0 - (-TAU * 40e3 / IF_HZ).exp()) as f32;
        self.sizes.push(self.plain.abs());
        self.gain += (1.0 - self.gain) * (1.0 / (0.02 * IF_HZ)) as f32;
        self.gain * self.deemphasis / full
    }

    /// After each look: keep the subcarrier, drop it, or pick one.
    fn choose(&mut self, pal: bool) {
        // but for the highest 2 %: for sound that is next to no difference, and noise clicks
        let n = self.sizes.len() * 49 / 50;
        self.deviation_khz = match self.sizes.get(n) {
            Some(_) => *self.sizes.select_nth_unstable_by(n, f32::total_cmp).1,
            None => 0.0,
        };
        self.sizes.clear();
        let auto = self.sound == Sound::Auto;
        // in PAL, what is at 4.5 MHz is the colour
        let possible = |c: &Subcarrier| !(auto && pal && c.mhz < 5.0);
        if let Some(a) = self.active {
            self.bad = if self.carriers[a].flatness > GONE {
                self.bad + 1
            } else {
                0
            };
            if self.bad >= 6 || !possible(&self.carriers[a]) {
                self.active = None;
            }
            return;
        }
        self.active = self
            .carriers
            .iter()
            .enumerate()
            .filter(|(_, c)| c.flatness < PRESENT && possible(c))
            .min_by(|a, b| a.1.flatness.total_cmp(&b.1.flatness))
            .map(|(k, _)| k);
        if let Some(a) = self.active {
            self.bad = 0;
            self.high_pass = 0.0;
            for c in &mut self.carriers {
                (c.sum, c.squares, c.n) = (0.0, 0.0, 0);
            }
            self.carriers[a].flatness = 0.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tone on a subcarrier comes out at its level and time, on whichever subcarrier it is.
    #[test]
    fn finds_and_demodulates_the_subcarrier() {
        for (mhz, dev, pal) in [(4.5, 25.0, false), (6.0, 50.0, true), (6.5, 50.0, false)] {
            let mut a = AudioDecoder::new(Sound::Auto, &[6.5, 6.0, 4.5], 8.0);
            let mut out = Vec::new();
            let mut phase = 0.0f64;
            let x: Vec<f32> = (0..8_000_000)
                .map(|n| {
                    let t = n as f64 / RATE_HZ;
                    let audio = (TAU * 400.0 * t).sin();
                    phase = (phase + (mhz * 1e6 + dev * 1e3 * audio) / RATE_HZ).fract();
                    (0.5 * (TAU * phase).cos()) as f32
                })
                .collect();
            for c in x.chunks(100_003) {
                a.feed(c, pal, &mut out);
            }
            assert_eq!(a.subcarrier(), Some(mhz));
            assert!((a.deviation_khz() as f64 / dev - 1.0).abs() < 0.05);
            assert!(
                (out.len() as f64 / 48e3 - 0.4).abs() < 0.001,
                "{}",
                out.len()
            );
            // least squares against the tone sent, after the level has settled
            let (mut s, mut c, mut p) = (0.0, 0.0, 0.0);
            let from = 13_200; // whole periods of 120 samples from here on
            for (n, v) in out.iter().enumerate().skip(from).take(4_800) {
                let w = TAU * 400.0 * n as f64 / 48e3;
                s += f64::from(*v) * w.sin() / 2400.0;
                c += f64::from(*v) * w.cos() / 2400.0;
                p += f64::from(v * v) / 4800.0;
            }
            // the de-emphasis turns 400 Hz by 7 or 11 degrees
            assert!((s.hypot(c) - 0.5).abs() < 0.02, "{mhz}: {s} {c}");
            assert!((-0.13..-0.04).contains(&c), "{mhz}: {s} {c}");
            let rest = p - (s * s + c * c) / 2.0;
            assert!(rest < 1e-5, "{mhz}: distortion {rest}");
        }
    }

    /// `seconds` of subcarriers (MHz, level) with a tone of `hz` at a deviation of 50 kHz.
    fn subcarriers(list: &[(f64, f64)], hz: f64, seconds: f64) -> Vec<f32> {
        (0..(seconds * RATE_HZ) as usize)
            .map(|n| {
                let t = n as f64 / RATE_HZ;
                let swing = 50e3 / hz * (1.0 - (TAU * hz * t).cos());
                list.iter()
                    .map(|(mhz, level)| level * (TAU * mhz * 1e6 * t + swing).cos())
                    .sum::<f64>() as f32
            })
            .collect()
    }

    #[test]
    fn the_deviation_does_not_depend_on_the_pitch() {
        let mut a = AudioDecoder::new(Sound::Auto, &[6.5, 6.0, 4.5], 8.0);
        a.feed(
            &subcarriers(&[(6.5, 0.5)], 5e3, 0.3),
            false,
            &mut Vec::new(),
        );
        assert!(
            (a.deviation_khz() - 50.0).abs() < 2.5,
            "{}",
            a.deviation_khz
        );
    }

    /// 4.5 MHz was picked before the picture turned out to be PAL.
    #[test]
    fn pal_moves_it_off_4_5_mhz() {
        let mut a = AudioDecoder::new(Sound::Auto, &[6.5, 6.0, 4.5], 8.0);
        let x = subcarriers(&[(4.5, 0.5)], 400.0, 0.2);
        a.feed(&x, false, &mut Vec::new());
        assert_eq!(a.subcarrier(), Some(4.5));
        let x = subcarriers(&[(4.5, 0.5), (6.0, 0.3)], 400.0, 0.2);
        a.feed(&x, true, &mut Vec::new());
        assert_eq!(a.subcarrier(), Some(6.0));
    }

    #[test]
    fn nothing_is_silence() {
        for level in [0.0, 3.0] {
            let mut a = AudioDecoder::new(Sound::Auto, &[6.5, 6.0, 4.5], 8.0);
            a.feed(&vec![level; 4_000_000], false, &mut Vec::new());
            assert_eq!(a.subcarrier(), None, "{level}");
        }
    }

    #[test]
    fn noise_is_silence() {
        let mut a = AudioDecoder::new(Sound::Auto, &[6.5, 6.0, 4.5], 8.0);
        let mut rng = crate::gen::Noise::new(1);
        let x: Vec<f32> = (0..4_000_000).map(|_| rng.gauss() as f32).collect();
        let mut out = Vec::new();
        a.feed(&x, false, &mut out);
        assert_eq!(a.subcarrier(), None);
        assert!(out.iter().all(|v| *v == 0.0));
    }

    /// A signal that is only fairly strong: no clicks, and the noise is not taken for sound.
    #[test]
    fn a_noisy_signal_does_not_click() {
        let s = crate::gen::TestSignal {
            cnr_db: 12.0,
            deviation_mhz: 8.0,
            sound: Some((6.5, 16.5)),
            ..crate::gen::TestSignal::new(crate::System::Ntsc)
        };
        let mut f = Vec::new();
        crate::fm::FmFrontEnd::new(RATE_HZ, 17e6, 0.0).process(&s.fm(2.0), &mut f);
        let mut a = AudioDecoder::new(Sound::Auto, &[6.5, 6.0, 4.5], 8.0);
        let mut out = Vec::new();
        a.feed(&f, false, &mut out);
        assert_eq!(a.subcarrier(), Some(6.5));
        assert!(a.deviation_khz() < 30.0, "{}", a.deviation_khz());
        // what is left without the tone, whole periods of it
        let out = &out[24_000..];
        let tone = |i: usize| (TAU * i as f64 / 48.0).sin_cos();
        let (mut p, mut q) = (0.0, 0.0);
        for (i, v) in out[..48_000].iter().enumerate() {
            let (s, c) = tone(i);
            p += s * f64::from(*v) / 24e3;
            q += c * f64::from(*v) / 24e3;
        }
        assert!((p.hypot(q) - 0.157).abs() < 0.005);
        for (i, v) in out.iter().enumerate() {
            let (s, c) = tone(i);
            let rest = f64::from(*v) - p * s - q * c;
            assert!(rest.abs() < 0.03, "{rest} at {i}");
        }
    }
}
