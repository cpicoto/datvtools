// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! MPEG-1 audio Layer II encoder (ISO/IEC 11172-3) for one channel at 48 kHz and 128 kbit/s.
//!
//! At this rate the sound of an FM subcarrier has bits to spare, so there is no hearing model:
//! each bit goes to the subband with the most noise left.

use std::f64::consts::PI;

/// Samples in a frame, and the bytes it becomes.
pub const FRAME: usize = 1152;
pub const FRAME_BYTES: usize = 384;

/// Subbands used (table B.2a).
const BANDS: usize = 27;

/// The synthesis window of the standard (table B.3) times 65536; the second half mirrors it.
#[rustfmt::skip]
const WINDOW: [i32; 257] = [
    0, -1, -1, -1, -1, -1, -1, -2, -2, -2, -2, -3, -3, -4, -4, -5,
    -5, -6, -7, -7, -8, -9, -10, -11, -13, -14, -16, -17, -19, -21, -24, -26,
    -29, -31, -35, -38, -41, -45, -49, -53, -58, -63, -68, -73, -79, -85, -91, -97,
    -104, -111, -117, -125, -132, -139, -147, -154, -161, -169, -176, -183, -190, -196, -202, -208,
    213, 218, 222, 225, 227, 228, 228, 227, 224, 221, 215, 208, 200, 189, 177, 163,
    146, 127, 106, 83, 57, 29, -2, -36, -72, -111, -153, -197, -244, -294, -347, -401,
    -459, -519, -581, -645, -711, -779, -848, -919, -991, -1064, -1137, -1210, -1283, -1356, -1428, -1498,
    -1567, -1634, -1698, -1759, -1817, -1870, -1919, -1962, -2001, -2032, -2057, -2075, -2085, -2087, -2080, -2063,
    2037, 2000, 1952, 1893, 1822, 1739, 1644, 1535, 1414, 1280, 1131, 970, 794, 605, 402, 185,
    -45, -288, -545, -814, -1095, -1388, -1692, -2006, -2330, -2663, -3004, -3351, -3705, -4063, -4425, -4788,
    -5153, -5517, -5879, -6237, -6589, -6935, -7271, -7597, -7910, -8209, -8491, -8755, -8998, -9219, -9416, -9585,
    -9727, -9838, -9916, -9959, -9966, -9935, -9863, -9750, -9592, -9389, -9139, -8840, -8492, -8092, -7640, -7134,
    6574, 5959, 5288, 4561, 3776, 2935, 2037, 1082, 70, -998, -2122, -3300, -4533, -5818, -7154, -8540,
    -9975, -11455, -12980, -14548, -16155, -17799, -19478, -21189, -22929, -24694, -26482, -28289, -30112, -31947, -33791, -35640,
    -37489, -39336, -41176, -43006, -44821, -46617, -48390, -50137, -51853, -53534, -55178, -56778, -58333, -59838, -61289, -62684,
    -64019, -65290, -66494, -67629, -68692, -69679, -70590, -71420, -72169, -72835, -73415, -73908, -74313, -74630, -74856, -74992,
    75038,
];

/// Quantiser steps by subband and allocation code (table B.2a); code 0 is "not sent".
const LOW: [u32; 15] = [
    3, 7, 15, 31, 63, 127, 255, 511, 1023, 2047, 4095, 8191, 16383, 32767, 65535,
];
const MIDDLE: [u32; 15] = [
    3, 5, 7, 9, 15, 31, 63, 127, 255, 511, 1023, 2047, 4095, 8191, 65535,
];
const HIGH: [u32; 7] = [3, 5, 7, 9, 15, 31, 65535];
const TOP: [u32; 3] = [3, 5, 65535];

fn steps(band: usize) -> (&'static [u32], u32) {
    match band {
        0..=2 => (&LOW, 4),
        3..=10 => (&MIDDLE, 4),
        11..=22 => (&HIGH, 3),
        _ => (&TOP, 2),
    }
}

/// Bits that 36 samples take with `n` steps; 3, 5 and 9 steps are sent three samples at a time.
fn sample_bits(n: u32) -> u32 {
    match n {
        3 => 12 * 5,
        5 => 12 * 7,
        9 => 12 * 10,
        _ => 36 * (n + 1).trailing_zeros(),
    }
}

/// One channel at 48 kHz in, frames of 24 ms out.
pub struct Mp2Encoder {
    /// The prototype filter, and the last 512 samples, newest first.
    filter: Vec<f64>,
    past: Vec<f64>,
    cosines: Vec<f64>,
    waiting: Vec<f32>,
}

impl Default for Mp2Encoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Mp2Encoder {
    pub fn new() -> Self {
        let filter = (0..512usize)
            .map(|i| {
                // the table changes its sign every other 64 values
                let d = WINDOW[i.min(512 - i)];
                let own = if (i.min(512 - i) / 64) % 2 == 1 {
                    -d
                } else {
                    d
                };
                let sign = if (i / 64) % 2 == 1 { -own } else { own };
                f64::from(sign) / 65536.0 / 32.0
            })
            .collect();
        let cosines = (0..32)
            .flat_map(|b| {
                (0..64).map(move |k| ((2 * b + 1) as f64 * (k as f64 - 16.0) * PI / 64.0).cos())
            })
            .collect();
        Self {
            filter,
            past: vec![0.0; 512],
            cosines,
            waiting: Vec::new(),
        }
    }

    /// Forgets the samples that wait for a full frame.
    pub fn restart(&mut self) {
        self.waiting.clear();
        self.past.fill(0.0);
    }

    /// Samples waiting for a full frame.
    pub fn waiting(&self) -> usize {
        self.waiting.len()
    }

    /// Takes samples (1.0 = full scale), appends the finished frames to `out`.
    pub fn feed(&mut self, x: &[f32], out: &mut Vec<Vec<u8>>) {
        let mut waiting = std::mem::take(&mut self.waiting);
        waiting.extend_from_slice(x);
        let mut frames = waiting.chunks_exact(FRAME);
        for f in &mut frames {
            out.push(self.frame(f));
        }
        self.waiting = frames.remainder().to_vec();
    }

    /// The 32 subbands, 36 samples each.
    fn analyse(&mut self, x: &[f32]) -> [[f64; 36]; 32] {
        let mut bands = [[0.0; 36]; 32];
        for (t, new) in x.chunks_exact(32).enumerate() {
            self.past.copy_within(..480, 32);
            for (p, v) in self.past[..32].iter_mut().rev().zip(new) {
                *p = f64::from(*v);
            }
            let mut folded = [0.0; 64];
            for (i, (h, v)) in self.filter.iter().zip(&self.past).enumerate() {
                folded[i % 64] += h * v;
            }
            for (b, c) in bands.iter_mut().zip(self.cosines.chunks_exact(64)) {
                b[t] = c.iter().zip(&folded).map(|(c, f)| c * f).sum();
            }
        }
        bands
    }

    fn frame(&mut self, x: &[f32]) -> Vec<u8> {
        let bands = self.analyse(x);
        // scale factors: 2^(1 - i/3) for 12 samples, the smallest that holds them
        let scale = |i: u32| 2f64.powf(1.0 - f64::from(i) / 3.0);
        let mut factors = [[62u32; 3]; BANDS];
        for (f, b) in factors.iter_mut().zip(&bands) {
            for (f, part) in f.iter_mut().zip(b.chunks_exact(12)) {
                let peak = part.iter().fold(0.0f64, |m, v| m.max(v.abs()));
                *f = (0..63).rev().find(|&i| scale(i) >= peak).unwrap_or(0);
            }
        }
        let same = |f: &[u32; 3]| f[0] == f[1] && f[1] == f[2];

        // header and allocation codes are always sent
        let fixed: u32 = 32 + (0..BANDS).map(|b| steps(b).1).sum::<u32>();
        let mut left = 8 * FRAME_BYTES as u32 - fixed;
        let mut codes = [0usize; BANDS];
        let mut full = [false; BANDS];
        loop {
            let next = (0..BANDS)
                .filter(|&b| !full[b])
                .map(|b| {
                    // noise now, in thirds of 6 dB: the scale factor less what the steps give
                    let loud = 62 - factors[b].iter().min().copied().unwrap_or(62);
                    let gained = match codes[b] {
                        0 => 0.0,
                        c => 3.0 * f64::from(steps(b).0[c - 1]).log2(),
                    };
                    // the ear is less sharp towards the top
                    (f64::from(loud) - gained - 0.35 * b as f64, b)
                })
                .max_by(|a, b| a.0.total_cmp(&b.0));
            let Some((_, b)) = next else { break };
            let table = steps(b).0;
            let c = codes[b];
            let silent = factors[b].iter().all(|&f| f == 62);
            if c == table.len() || silent {
                full[b] = true;
                continue;
            }
            let extra = if c == 0 {
                let side = if same(&factors[b]) { 2 + 6 } else { 2 + 18 };
                sample_bits(table[0]) + side
            } else {
                sample_bits(table[c]) - sample_bits(table[c - 1])
            };
            if extra > left {
                full[b] = true;
                continue;
            }
            left -= extra;
            codes[b] += 1;
        }

        let mut w = BitWriter::default();
        // sync, MPEG-1, Layer II, no CRC; 128 kbit/s, 48 kHz; one channel
        w.put(0xFFFD, 16);
        w.put(0b1000_0100, 8);
        w.put(0b1100_0000, 8);
        for (b, c) in codes.iter().enumerate() {
            w.put(*c as u32, steps(b).1);
        }
        let sent = || (0..BANDS).filter(|&b| codes[b] > 0);
        for b in sent() {
            // 2: one factor for the whole frame, 0: three
            w.put(if same(&factors[b]) { 2 } else { 0 }, 2);
        }
        for b in sent() {
            let n = if same(&factors[b]) { 1 } else { 3 };
            for f in &factors[b][..n] {
                w.put(*f, 6);
            }
        }
        for t in (0..36).step_by(3) {
            for b in sent() {
                let n = steps(b).0[codes[b] - 1];
                let s = scale(factors[b][t / 12]);
                let q = [0, 1, 2].map(|k| {
                    let v = bands[b][t + k] / s;
                    let c = (v * f64::from(n) + f64::from(n - 1)) / 2.0;
                    c.round().clamp(0.0, f64::from(n - 1)) as u32
                });
                match n {
                    3 => w.put(q[0] + 3 * q[1] + 9 * q[2], 5),
                    5 => w.put(q[0] + 5 * q[1] + 25 * q[2], 7),
                    9 => w.put(q[0] + 9 * q[1] + 81 * q[2], 10),
                    _ => q.iter().for_each(|&q| w.put(q, (n + 1).trailing_zeros())),
                }
            }
        }
        let mut out = w.finish();
        out.resize(FRAME_BYTES, 0);
        out
    }
}

/// Writes bits, first bit highest.
#[derive(Default)]
pub(crate) struct BitWriter {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl BitWriter {
    /// The low `bits` (up to 32) bits of `v`.
    #[inline]
    pub(crate) fn put(&mut self, v: u32, bits: u32) {
        self.acc = (self.acc << bits) | (u64::from(v) & ((1u64 << bits) - 1));
        self.n += bits;
        while self.n >= 8 {
            self.n -= 8;
            self.out.push((self.acc >> self.n) as u8);
        }
    }

    /// Zero bits up to the next whole byte.
    pub(crate) fn align(&mut self) {
        if self.n > 0 {
            self.put(0, 8 - self.n);
        }
    }

    /// Bits written so far.
    pub(crate) fn bits(&self) -> usize {
        self.out.len() * 8 + self.n as usize
    }

    pub(crate) fn finish(mut self) -> Vec<u8> {
        self.align();
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The subbands of a decoder with the standard's synthesis filter give the input back: the
    /// window table and the analysis are right.
    #[test]
    #[allow(clippy::needless_range_loop)] // the formulas of the standard
    fn analysis_and_synthesis_give_the_input_back() {
        let mut e = Mp2Encoder::new();
        let mut rng = crate::gen::Noise::new(3);
        let x: Vec<f32> = (0..FRAME * 4).map(|_| (0.2 * rng.gauss()) as f32).collect();
        let window = |i: usize| {
            let d = f64::from(WINDOW[i.min(512 - i)]);
            // the second half mirrors the first with the signs of its own blocks
            let flips = (i.min(512 - i) / 64) % 2 != (i / 64) % 2;
            (if flips { -d } else { d }) / 65536.0
        };
        let mut v = vec![0.0f64; 1024];
        let mut y = Vec::new();
        for f in x.chunks_exact(FRAME) {
            let bands = e.analyse(f);
            for t in 0..36 {
                v.copy_within(..960, 64);
                for (i, v) in v[..64].iter_mut().enumerate() {
                    *v = (0..32)
                        .map(|k| {
                            ((16 + i) as f64 * (2 * k + 1) as f64 * PI / 64.0).cos() * bands[k][t]
                        })
                        .sum();
                }
                for j in 0..32 {
                    y.push(
                        (0..8)
                            .map(|i| {
                                v[i * 128 + j] * window(i * 64 + j)
                                    + v[i * 128 + 96 + j] * window(i * 64 + 32 + j)
                            })
                            .sum::<f64>(),
                    );
                }
            }
        }
        // the two filters delay by 481 samples
        let (mut err, mut power) = (0.0, 0.0);
        for (a, b) in x[..3000].iter().zip(&y[481..]) {
            err += (f64::from(*a) - b).powi(2);
            power += f64::from(*a).powi(2);
        }
        assert!(10.0 * (power / err).log10() > 80.0, "{err} {power}");
    }

    #[test]
    fn frames_are_whole() {
        let mut e = Mp2Encoder::new();
        let mut out = Vec::new();
        let x: Vec<f32> = (0..5000)
            .map(|n| (0.9 * (n as f64 * 0.13).sin()) as f32)
            .collect();
        e.feed(&x, &mut out);
        assert_eq!(out.len(), 4);
        assert_eq!(e.waiting(), 5000 - 4 * FRAME);
        for f in &out {
            assert_eq!(f.len(), FRAME_BYTES);
            assert_eq!(f[..4], [0xFF, 0xFD, 0x84, 0xC0]);
        }
    }
}
