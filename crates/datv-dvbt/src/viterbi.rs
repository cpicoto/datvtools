// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Kristijonas Adomaitis and OnAir contributors
// Rust port for datvrepeater (C) 2026 cpicoto. Based on OnAir by Kristijonas Adomaitis - https://on-air.dev
// From OnAir's rust/onair_fec/src/viterbi.rs (the portable decoder) and `Viterbi::decode` of
// core/src/dvbt/dvbt.cpp (chunks of 16384 steps with 192 steps of overlap each side).

//! Soft-decision Viterbi decoder of the K = 7 code (171, 133 octal) of DVB-T, punctured positions
//! given as 0. 64 states, saturating `i16` metrics renormalised every four steps.

use crate::pool::Pool;

const fn sig(j: usize, g: u32) -> i16 {
    if ((2 * j) as u32 & g).count_ones() & 1 == 1 {
        -1
    } else {
        1
    }
}

const SIG_X: [i16; 32] = {
    let mut t = [0i16; 32];
    let mut j = 0;
    while j < 32 {
        t[j] = sig(j, 0x79);
        j += 1;
    }
    t
};
const SIG_Y: [i16; 32] = {
    let mut t = [0i16; 32];
    let mut j = 0;
    while j < 32 {
        t[j] = sig(j, 0x5B);
        j += 1;
    }
    t
};

fn traceback(pm: &[i16; 64], dec: &[[u8; 64]], bits: &mut [u8]) -> i32 {
    let mut state = 0usize;
    let mut bm = pm[0] as i32;
    for (s, &m) in pm.iter().enumerate().skip(1) {
        if m as i32 > bm {
            bm = m as i32;
            state = s;
        }
    }
    for (bit, d) in bits.iter_mut().zip(dec).rev() {
        *bit = (state >> 5) as u8;
        state = ((state & 31) << 1) | usize::from(d[state & 63]);
    }
    bm
}

/// One trellis step: the new metrics from `n`, and for every state which branch won. Plain loops
/// over fixed arrays, which the compiler turns into vector instructions.
#[inline]
fn step(n: &[i16; 64], a: i16, b: i16, nn: &mut [i16; 64], d: &mut [u8; 64]) {
    let (mut ev, mut od, mut m) = ([0i16; 32], [0i16; 32], [0i16; 32]);
    for j in 0..32 {
        ev[j] = n[2 * j];
        od[j] = n[2 * j + 1];
    }
    for j in 0..32 {
        m[j] = SIG_X[j]
            .wrapping_mul(a)
            .wrapping_add(SIG_Y[j].wrapping_mul(b));
    }
    let (n0, n1) = nn.split_at_mut(32);
    let (d0, d1) = d.split_at_mut(32);
    for j in 0..32 {
        let p0 = ev[j].saturating_add(m[j]);
        let p1 = od[j].saturating_sub(m[j]);
        n0[j] = p0.max(p1);
        d0[j] = u8::from(p1 > p0);
    }
    for j in 0..32 {
        let r0 = ev[j].saturating_sub(m[j]);
        let r1 = od[j].saturating_add(m[j]);
        n1[j] = r0.max(r1);
        d1[j] = u8::from(r1 > r0);
    }
}

/// Decodes `soft.len() / 2` steps into `bits`; returns the final path metric.
pub fn range(soft: &[i8], bits: &mut [u8], dec: &mut Vec<[u8; 64]>) -> i64 {
    let steps = soft.len() / 2;
    dec.resize(steps, [0; 64]);
    let mut off: i64 = 0;
    let mut n = [0i16; 64];
    let mut nn = [0i16; 64];
    for (t, (ab, d)) in soft.chunks_exact(2).zip(dec.iter_mut()).enumerate() {
        step(&n, ab[0] as i16, ab[1] as i16, &mut nn, d);
        if t & 3 == 3 {
            let top = nn.iter().fold(i16::MIN, |x, &y| x.max(y));
            off += top as i64;
            for v in nn.iter_mut() {
                *v = v.wrapping_sub(top);
            }
        }
        std::mem::swap(&mut n, &mut nn);
    }
    off + traceback(&n, &dec[..steps], &mut bits[..steps]) as i64
}

/// Memory of one thread, kept from block to block: a new megabyte each time costs about as much
/// as the decoding.
#[derive(Default)]
struct Work {
    bits: Vec<u8>,
    dec: Vec<[u8; 64]>,
}

/// A chunk with its overlap: which steps of it to keep.
struct Chunk {
    soft: Vec<i8>,
    keep: std::ops::Range<usize>,
}

fn chunk(w: &mut Work, c: Chunk) -> (Vec<u8>, i64) {
    w.bits.resize(c.soft.len() / 2, 0);
    let metric = range(&c.soft, &mut w.bits, &mut w.dec);
    (w.bits[c.keep].to_vec(), metric)
}

/// Decoder of whole soft streams, in overlapping chunks that several threads share.
pub struct Viterbi {
    pool: Pool<Work, Chunk, (Vec<u8>, i64)>,
}

impl Default for Viterbi {
    fn default() -> Self {
        Self {
            pool: Pool::new(chunk),
        }
    }
}

impl Viterbi {
    /// Decodes a whole soft stream (pairs per step); returns the summed metric.
    pub fn decode(&mut self, soft: &[i8], out: &mut Vec<u8>) -> i64 {
        const C: usize = 16384;
        const L: usize = 192;
        let steps = soft.len() / 2;
        let chunks = (0..steps)
            .step_by(C)
            .map(|a| {
                let b = (a + C).min(steps);
                let lo = a.saturating_sub(L);
                let hi = (b + L).min(steps);
                Chunk {
                    soft: soft[2 * lo..2 * hi].to_vec(),
                    keep: a - lo..b - lo,
                }
            })
            .collect();
        out.clear();
        let mut metric = 0;
        for (bits, m) in self.pool.run(chunks) {
            out.extend_from_slice(&bits);
            metric += m;
        }
        metric
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coding::{depuncture, InnerEncoder};

    #[test]
    fn decodes_every_rate_with_noise() {
        let mut seed = 7u32;
        let mut rnd = || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            seed >> 16
        };
        for rate in 0..5u8 {
            let bits: Vec<u8> = (0..20000).map(|_| (rnd() & 1) as u8).collect();
            let mut enc = InnerEncoder::new(rate);
            let mut coded = Vec::new();
            enc.encode(&bits, &mut coded);
            let llr: Vec<f32> = coded
                .iter()
                .map(|&c| {
                    let noise = (rnd() % 1000) as f32 / 1000.0 - 0.5;
                    (if c == 1 { -1.0 } else { 1.0 }) + 0.6 * noise
                })
                .collect();
            let mut soft = Vec::new();
            depuncture(&llr, rate, 0, 20.0, &mut soft);
            let mut out = Vec::new();
            Viterbi::default().decode(&soft, &mut out);
            let n = bits.len() - 200;
            let errs = out[..n]
                .iter()
                .zip(&bits[..n])
                .filter(|(a, b)| a != b)
                .count();
            assert_eq!(errs, 0, "rate {rate}");
        }
    }
}
