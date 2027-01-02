// SPDX-License-Identifier: LGPL-2.1-only
// Copyright (C) David Rowe and the Codec 2 contributors. Ported to Rust 2027 by cpicoto.

//! The decoder of Codec 2 (https://github.com/drowe67/codec2, commit 19e36ba) for the modes from
//! 3200 to 1200 bit/s: src/codec2.c, quantise.c, interp.c, lsp.c, phase.c, declick.c and sine.c.
//! Its two small Fourier transforms are summed directly, because only few of their inputs are not
//! zero. The output is that of the C decoder but for rounding (tests/reference.rs).

use std::f64::consts::{PI, TAU};

use crate::tables;

/// Samples a second of the sound.
pub const RATE_HZ: usize = 8000;
/// Samples in one step of the synthesis, 10 ms.
const STEP: usize = 80;
/// Order of the linear prediction.
const ORDER: usize = 10;
/// Size of the Fourier transforms.
const FFT: usize = 512;
/// Most harmonics: the lowest pitch is 50 Hz.
const HARMONICS: usize = 80;
/// Limits of the pitch in radians per sample: 160 and 20 samples.
const PITCH_MIN: f32 = (TAU / 160.0) as f32;
const PITCH_MAX: f32 = (TAU / 20.0) as f32;
/// Hz to radians per sample.
const HZ: f64 = PI / 4000.0;

/// Bit rate of the codec. The numbers are those of the C library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    M3200,
    M2400,
    M1600,
    M1400,
    M1300,
    M1200,
}

impl Mode {
    /// From the number the C library gives the mode. 700C (8) is not decoded.
    pub fn from_number(n: u8) -> Option<Self> {
        Some(match n {
            0 => Self::M3200,
            1 => Self::M2400,
            2 => Self::M1600,
            3 => Self::M1400,
            4 => Self::M1300,
            5 => Self::M1200,
            _ => return None,
        })
    }

    pub fn bits_per_second(self) -> u32 {
        (self.frame_bits() * RATE_HZ / self.frame_samples()) as u32
    }

    /// Bits of one frame.
    pub fn frame_bits(self) -> usize {
        match self {
            Self::M3200 | Self::M1600 => 64,
            Self::M2400 | Self::M1200 => 48,
            Self::M1400 => 56,
            Self::M1300 => 52,
        }
    }

    /// Samples one frame becomes: 20 or 40 ms.
    pub fn frame_samples(self) -> usize {
        self.steps() * STEP
    }

    fn steps(self) -> usize {
        match self {
            Self::M3200 | Self::M2400 => 2,
            _ => 4,
        }
    }
}

/// What the synthesis needs to know about 10 ms.
#[derive(Clone, Copy, Default)]
struct Step {
    voiced: bool,
    /// Pitch in radians per sample.
    pitch: f32,
    energy: f32,
    /// Line spectral pairs in radians.
    lsp: [f32; ORDER],
}

pub struct Decoder {
    mode: Mode,
    last: Step,
    /// Memory of the pitch and energy predictor.
    pitch_energy: [f32; 2],
    /// Phase of the pitch pulses.
    phase: f32,
    /// Level of the background noise in dB.
    background: f32,
    random: u32,
    window: [f32; 2 * STEP],
    overlap: [f32; 2 * STEP],
    cos: Vec<f32>,
}

impl Decoder {
    pub fn new(mode: Mode) -> Self {
        let mut lsp = [0.0; ORDER];
        for (i, l) in lsp.iter_mut().enumerate() {
            *l = (i as f64 * PI / (ORDER + 1) as f64) as f32;
        }
        // rises over 10 ms, falls over the next 10
        let mut window = [0.0; 2 * STEP];
        for (i, w) in window.iter_mut().enumerate() {
            *w = i.min(2 * STEP - i) as f32 / STEP as f32;
        }
        Self {
            mode,
            last: Step {
                voiced: false,
                pitch: PITCH_MIN,
                energy: 1.0,
                lsp,
            },
            pitch_energy: [0.0; 2],
            phase: 0.0,
            background: 0.0,
            random: 1,
            window,
            overlap: [0.0; 2 * STEP],
            cos: (0..FFT)
                .map(|i| (TAU * i as f64 / FFT as f64).cos() as f32)
                .collect(),
        }
    }

    /// Decodes the frame that starts at bit `at` of `data` (highest bit of a byte first) and
    /// appends its samples to `out`. Bits past the end count as 0.
    pub fn decode(&mut self, data: &[u8], at: usize, out: &mut Vec<i16>) {
        let mut b = Bits { data, at };
        let n = self.mode.steps();
        let mut s = [Step::default(); 4];
        match self.mode {
            Mode::M3200 => {
                s[0].voiced = b.flag();
                s[1].voiced = b.flag();
                s[1].pitch = pitch(b.take(7));
                s[1].energy = energy(b.take(5));
                let mut hz = 0.0f32;
                for (l, book) in s[1].lsp.iter_mut().zip(tables::LSP_STEP) {
                    hz += b.entry(book);
                    *l = (HZ * f64::from(hz)) as f32;
                }
            }
            Mode::M2400 => {
                s[0].voiced = b.flag();
                s[1].voiced = b.flag();
                self.pitch_and_energy(&mut s[1], b.take(8));
                s[1].lsp = scalar_lsp(&mut b);
            }
            Mode::M1600 | Mode::M1400 | Mode::M1200 => {
                for i in [0, 2] {
                    s[i].voiced = b.flag();
                    s[i + 1].voiced = b.flag();
                    if self.mode == Mode::M1600 {
                        s[i + 1].pitch = pitch(b.take(7));
                        s[i + 1].energy = energy(b.take(5));
                    } else {
                        self.pitch_and_energy(&mut s[i + 1], b.take(8));
                    }
                }
                s[3].lsp = if self.mode == Mode::M1200 {
                    vector_lsp(&mut b)
                } else {
                    scalar_lsp(&mut b)
                };
            }
            Mode::M1300 => {
                for s in &mut s {
                    s.voiced = b.flag();
                }
                s[3].pitch = pitch(b.take(7));
                s[3].energy = energy(b.take(5));
                s[3].lsp = scalar_lsp(&mut b);
            }
        }

        // the steps in between
        let end = s[n - 1];
        for (i, s) in s[..n - 1].iter_mut().enumerate() {
            let w = (i + 1) as f64 / n as f64;
            for (l, (a, b)) in s.lsp.iter_mut().zip(self.last.lsp.iter().zip(&end.lsp)) {
                *l = between(*a, *b, w);
            }
        }
        if self.mode == Mode::M1300 {
            for (i, s) in s[..3].iter_mut().enumerate() {
                let w = (i + 1) as f64 / 4.0;
                interpolate_pitch(s, &self.last, &end, w);
                s.energy = pow10(between(self.last.energy.log10(), end.energy.log10(), w));
            }
        } else {
            let mut before = self.last;
            for pair in s[..n].chunks_exact_mut(2) {
                let after = pair[1];
                interpolate_pitch(&mut pair[0], &before, &after, 0.5);
                pair[0].energy = (before.energy * after.energy).sqrt();
                before = after;
            }
        }
        for s in &s[..n] {
            self.synthesise(s, out);
        }
        self.last = end;
    }

    fn pitch_and_energy(&mut self, s: &mut Step, index: usize) {
        let m = &mut self.pitch_energy;
        m[0] = 0.8 * m[0] + tables::PITCH_ENERGY[2 * index];
        m[1] = 0.9 * m[1] + tables::PITCH_ENERGY[2 * index + 1];
        let pitch = (f64::from(m[0].exp2()) * (PI * 50.0) / 4000.0) as f32;
        s.pitch = pitch.clamp(PITCH_MIN, PITCH_MAX);
        s.energy = pow10(m[1] / 10.0);
    }

    fn random_phase(&mut self) -> f32 {
        self.random = self.random.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (TAU * f64::from((self.random / 65536) % 32768) / 32767.0) as f32
    }

    /// The spectrum of a filter with these coefficients, at the first `FFT / 2 + 1` frequencies.
    fn spectrum(&self, a: &[f32; ORDER + 1]) -> [(f32, f32); FFT / 2 + 1] {
        let mut out = [(0.0, 0.0); FFT / 2 + 1];
        for (k, out) in out.iter_mut().enumerate() {
            for (i, a) in a.iter().enumerate() {
                out.0 += a * self.cos[(k * i) % FFT];
                // -sin(x) = cos(x + a quarter turn)
                out.1 += a * self.cos[(k * i + FFT / 4) % FFT];
            }
        }
        out
    }

    /// Appends 10 ms of sound: a sum of the harmonics of the pitch.
    fn synthesise(&mut self, s: &Step, out: &mut Vec<i16>) {
        let filter = lsp_to_lpc(&s.lsp);
        let response = self.spectrum(&filter);
        let power = self.power(&filter, &response, s.energy);
        let harmonics = harmonics(s.pitch);
        // The pitches of some modes put harmonics exactly between two frequencies. Which one is
        // taken then depends on the rounding, so each of these three rounds as the C code does.
        let bin = (TAU / FFT as f64) as f32;
        let edge = |m: f64| (m * f64::from(s.pitch) / f64::from(bin) + 0.5) as usize;
        let sampled = |m: usize| (f64::from(m as f32 * s.pitch / bin) + 0.5) as usize;
        let line = |m: usize| (f64::from(m as f32 * s.pitch * FFT as f32) / TAU + 0.5) as usize;

        let mut level = [0.0f32; HARMONICS + 1];
        for (m, a) in level.iter_mut().enumerate().take(harmonics + 1).skip(1) {
            let band = edge(m as f64 - 0.5)..edge(m as f64 + 0.5).min(FFT / 2);
            *a = power.get(band).unwrap_or(&[]).iter().sum::<f32>().sqrt();
        }
        if f64::from(s.pitch) < PI * 150.0 / 4000.0 {
            level[1] *= 0.032;
        }

        // pulses at the pitch, or noise, through the filter 1 / A
        self.phase += s.pitch * STEP as f32;
        // in double precision as in C: this adds up over the whole transmission
        let turns = ((f64::from(self.phase) / TAU + 0.5) as f32).floor();
        self.phase = (f64::from(self.phase) - TAU * f64::from(turns)) as f32;
        let mut phases = [0.0f32; HARMONICS + 1];
        for (m, p) in phases.iter_mut().enumerate().take(harmonics + 1).skip(1) {
            let excitation = if s.voiced {
                self.phase * m as f32
            } else {
                self.random_phase()
            };
            let (sin, cos) = excitation.sin_cos();
            let (re, im) = response[sampled(m).min(FFT / 2)];
            *p = (re * sin - im * cos).atan2(re * cos + im * sin + 1e-12);
        }

        // harmonics below the background noise get random phases, or they sound like clicks
        let mean = level[1..=harmonics].iter().map(|a| a * a).sum::<f32>() + 1e-12;
        let mean = 10.0 * (mean / harmonics as f32).log10();
        if mean < 40.0 && !s.voiced {
            self.background = self.background * 0.9 + mean * 0.1;
        }
        if s.voiced {
            let limit = pow10((self.background + 6.0) / 20.0);
            for (a, p) in level[1..=harmonics].iter().zip(&mut phases[1..]) {
                if *a < limit {
                    *p = self.random_phase();
                }
            }
        }

        let mut lines = [(0.0f32, 0.0f32); FFT / 2];
        for m in 1..=harmonics {
            let (sin, cos) = phases[m].sin_cos();
            lines[line(m).min(FFT / 2 - 1)] = (level[m] * cos, level[m] * sin);
        }
        self.overlap.copy_within(STEP.., 0);
        self.overlap[STEP..].fill(0.0);
        for (i, (sum, w)) in self.overlap.iter_mut().zip(&self.window).enumerate() {
            // the middle of the window is time 0
            let n = (i + 1 + FFT - STEP) % FFT;
            let x: f32 = lines
                .iter()
                .enumerate()
                .filter(|(_, l)| **l != (0.0, 0.0))
                .map(|(k, (re, im))| {
                    re * self.cos[(k * n) % FFT] + im * self.cos[(k * n + FFT / 4) % FFT]
                })
                .sum();
            *sum += 2.0 * x * w;
        }

        // bit errors can make it very loud: 1 dB too much is taken down by 2
        let peak = self.overlap[..STEP].iter().fold(0.0f32, |m, v| m.max(*v)) / 30000.0;
        let gain = if peak > 1.0 { 1.0 / (peak * peak) } else { 1.0 };
        for v in &mut self.overlap[..STEP] {
            *v *= gain;
            out.push(v.clamp(-32767.0, 32767.0) as i16);
        }
    }

    /// Power of the speech by frequency, with the formants raised.
    fn power(
        &self,
        filter: &[f32; ORDER + 1],
        response: &[(f32, f32)],
        energy: f32,
    ) -> [f32; FFT / 2] {
        let mut weighted = *filter;
        let mut c = 1.0;
        for w in &mut weighted {
            *w *= c;
            c *= 0.5;
        }
        let weight = self.spectrum(&weighted);
        let mut power = [0.0f32; FFT / 2];
        let (mut before, mut after) = (1e-4f32, 1e-4f32);
        for (p, (a, w)) in power.iter_mut().zip(response.iter().zip(&weight)) {
            *p = 1.0 / (a.0 * a.0 + a.1 * a.1 + 1e-6);
            before += *p;
            let r = ((w.0 * w.0 + w.1 * w.1) * *p).sqrt().powf(0.2);
            *p *= r * r;
            after += *p;
        }
        let gain = before / after * energy;
        for (i, p) in power.iter_mut().enumerate() {
            // 3 dB more below 1 kHz
            *p *= if i < FFT / 8 { gain * 1.96 } else { gain };
        }
        power
    }
}

/// Reads numbers, highest bit first.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    /// `n` bits in Gray code.
    fn take(&mut self, n: usize) -> usize {
        let (mut value, mut bit) = (0, 0);
        for _ in 0..n {
            let byte = self.data.get(self.at / 8).copied().unwrap_or(0);
            bit ^= usize::from(byte >> (7 - self.at % 8) & 1);
            value = value << 1 | bit;
            self.at += 1;
        }
        value
    }

    fn flag(&mut self) -> bool {
        self.take(1) == 1
    }

    /// The entry of `book` that the next bits name.
    fn entry(&mut self, book: &[f32]) -> f32 {
        book[self.take(book.len().trailing_zeros() as usize)]
    }
}

fn pow10(x: f32) -> f32 {
    10f32.powf(x)
}

fn between(a: f32, b: f32, w: f64) -> f32 {
    ((1.0 - w) * f64::from(a) + w * f64::from(b)) as f32
}

fn pitch(index: usize) -> f32 {
    PITCH_MIN + (PITCH_MAX - PITCH_MIN) / 128.0 * index as f32
}

/// -10 to 40 dB.
fn energy(index: usize) -> f32 {
    pow10((-10.0 + 50.0 / 32.0 * index as f32) / 10.0)
}

fn harmonics(pitch: f32) -> usize {
    ((PI / f64::from(pitch)) as usize).clamp(1, HARMONICS)
}

fn interpolate_pitch(s: &mut Step, before: &Step, after: &Step, w: f64) {
    // one voiced step alone is probably a mistake
    s.voiced &= before.voiced || after.voiced;
    s.pitch = match (s.voiced, before.voiced, after.voiced) {
        (false, ..) => PITCH_MIN,
        (_, true, true) => between(before.pitch, after.pitch, w),
        (_, false, _) => after.pitch,
        (_, true, false) => before.pitch,
    };
}

fn scalar_lsp(b: &mut Bits<'_>) -> [f32; ORDER] {
    let mut lsp = [0.0; ORDER];
    for (l, book) in lsp.iter_mut().zip(tables::LSP) {
        *l = (HZ * f64::from(b.entry(book))) as f32;
    }
    order(&mut lsp);
    lsp
}

fn vector_lsp(b: &mut Bits<'_>) -> [f32; ORDER] {
    let (n1, n2, n3) = (b.take(9), b.take(9), b.take(9));
    let mut lsp = [0.0; ORDER];
    for (i, l) in lsp.iter_mut().enumerate() {
        let second = if i % 2 == 0 {
            tables::LSP_VQ2[5 * n2 + i / 2]
        } else {
            tables::LSP_VQ3[5 * n3 + i / 2]
        };
        *l = tables::LSP_VQ1[10 * n1 + i] + second;
    }
    order(&mut lsp);
    lsp
}

/// Puts the pairs in order, and some distance between them.
fn order(lsp: &mut [f32; ORDER]) {
    let mut i = 1;
    while i < ORDER {
        if lsp[i] < lsp[i - 1] {
            let low = lsp[i - 1];
            lsp[i - 1] = lsp[i] - 0.1;
            lsp[i] = low + 0.1;
            // as in the original, which does not look at the first two again
            i = 1;
        }
        i += 1;
    }
    for i in 1..ORDER {
        let least = (HZ * if i < 4 { 50.0 } else { 100.0 }) as f32;
        if lsp[i] - lsp[i - 1] < least {
            lsp[i] = lsp[i - 1] + least;
        }
    }
}

/// The prediction filter: half the sum of two polynomials, each a product of second-order ones.
fn lsp_to_lpc(lsp: &[f32; ORDER]) -> [f32; ORDER + 1] {
    let x = lsp.map(f32::cos);
    let mut memory = [0.0f32; 2 * ORDER + 2];
    let mut a = [0.0; ORDER + 1];
    let (mut in1, mut in2) = (1.0f32, 1.0f32);
    for a in &mut a {
        for (x, m) in x.chunks_exact(2).zip(memory.chunks_exact_mut(4)) {
            let out1 = in1 - 2.0 * x[0] * m[0] + m[1];
            let out2 = in2 - 2.0 * x[1] * m[2] + m[3];
            m[1] = m[0];
            m[3] = m[2];
            m[0] = in1;
            m[2] = in2;
            in1 = out1;
            in2 = out2;
        }
        *a = 0.5 * (in1 + memory[2 * ORDER] + in2 - memory[2 * ORDER + 1]);
        memory[2 * ORDER] = in1;
        memory[2 * ORDER + 1] = in2;
        in1 = 0.0;
        in2 = 0.0;
    }
    a
}
