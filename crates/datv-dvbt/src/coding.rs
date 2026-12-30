// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Kristijonas Adomaitis and OnAir contributors
// Rust port for datvrepeater (C) 2026 cpicoto. Based on OnAir by Kristijonas Adomaitis - https://on-air.dev

//! The DVB-T channel-coding chain (EN 300 744 4.3), from `core/src/dvbt/dvbt.cpp`: energy
//! dispersal, outer (Forney) interleaver, inner code and puncturing, bit and symbol interleavers,
//! constellations and the soft demapper. The transmit-side stages exist for the test generator.

use std::sync::OnceLock;

use rustfft::num_complex::Complex32 as C32;

use crate::params::*;

// ------------------------------------------------------------------------------ constellation

/// Constellation (label -> point) for a modulation and hierarchy (EN 300 744 figures 9a-9c,
/// normalised to unit average power). y0 (the MSB) is the sign of the real part, y1 of the
/// imaginary part; the remaining bits per axis are a Gray-coded level count from the outside in.
pub fn constellation(modulation: u8, hier: u8) -> Vec<C32> {
    let bits = bits_per_cell(modulation);
    let axis_bits = bits / 2;
    let outermost = (1i32 << axis_bits) - 1
        + if modulation == QPSK {
            0
        } else {
            alpha_of(hier) as i32 - 1
        };
    let level = |word: u32, first: usize| -> f32 {
        let y = |i: usize| (word >> (bits - 1 - i)) & 1;
        let (mut binary, mut index) = (0u32, 0u32);
        let mut i = first + 2;
        while i < bits {
            binary ^= y(i);
            index = (index << 1) | binary;
            i += 2;
        }
        let magnitude = outermost - 2 * index as i32;
        if y(first) == 1 {
            -magnitude as f32
        } else {
            magnitude as f32
        }
    };
    let n = 1usize << bits;
    let mut pts: Vec<C32> = (0..n as u32)
        .map(|w| C32::new(level(w, 0), level(w, 1)))
        .collect();
    let energy: f32 = pts.iter().map(|p| p.norm_sqr()).sum();
    let scale = 1.0 / (energy / n as f32).sqrt();
    for p in pts.iter_mut() {
        *p *= scale;
    }
    pts
}

/// Maps words to cells.
pub fn map_symbol(words: &[u8], modulation: u8, hier: u8) -> Vec<C32> {
    let pts = constellation(modulation, hier);
    words.iter().map(|&w| pts[w as usize]).collect()
}

/// Per-axis LLR lookup tables of the max-log demapper (the C++ `AxisTables` table form).
struct AxisTables {
    r: f32,
    scale: f32,
    nbits: usize,
    axis: [usize; 6],
    lut: [Vec<f32>; 6],
}

const LUT_G: usize = 1024;

fn axis_tables(modulation: u8, hier: u8) -> &'static AxisTables {
    static T: OnceLock<Vec<AxisTables>> = OnceLock::new();
    let all = T.get_or_init(|| {
        let mut v = Vec::new();
        for m in 0..3u8 {
            for h in 0..4u8 {
                v.push(build_axis_tables(m, h));
            }
        }
        v
    });
    &all[(modulation.min(2) as usize) * 4 + hier.min(3) as usize]
}

fn build_axis_tables(modulation: u8, hier: u8) -> AxisTables {
    let pts = constellation(modulation, hier);
    let m = bits_per_cell(modulation);
    let mx = pts
        .iter()
        .map(|p| p.re.abs().max(p.im.abs()))
        .fold(0.0f32, f32::max);
    let r = mx + 1.2;
    let scale = LUT_G as f32 / (2.0 * r);
    let mut axis = [0usize; 6];
    let mut lut: [Vec<f32>; 6] = Default::default();
    for j in 0..m {
        let sh = m - 1 - j;
        let moves_re = (0..(1usize << m)).any(|i| (pts[i].re - pts[i ^ (1 << sh)].re).abs() > 1e-6);
        axis[j] = if moves_re { 0 } else { 1 };
        lut[j] = (0..=LUT_G + 1)
            .map(|g| {
                let y = -r + g as f32 / scale;
                let (mut m0, mut m1) = (f32::MAX, f32::MAX);
                for (i, p) in pts.iter().enumerate() {
                    let c = if moves_re { p.re } else { p.im };
                    let e = (y - c) * (y - c);
                    if (i >> sh) & 1 == 1 {
                        m1 = m1.min(e);
                    } else {
                        m0 = m0.min(e);
                    }
                }
                m1 - m0
            })
            .collect();
    }
    AxisTables {
        r,
        scale,
        nbits: m,
        axis,
        lut,
    }
}

/// Max-log bit LLRs of cells with per-cell noise variance: `llr[cell * v + b]`, b = 0 the MSB;
/// positive means bit 0.
pub fn demap(cells: &[C32], n0: &[f32], modulation: u8, hier: u8, llr: &mut [f32]) {
    let t = axis_tables(modulation, hier);
    let m = t.nbits;
    for (c, (cell, &nv)) in cells.iter().zip(n0.iter()).enumerate() {
        let w = 1.0 / (2.0 * nv).max(1e-9);
        let y = [cell.re, cell.im];
        for j in 0..m {
            let mut tt = (y[t.axis[j]] + t.r) * t.scale;
            tt = tt.clamp(0.0, LUT_G as f32 - 0.001);
            let i = tt as usize;
            let fr = tt - i as f32;
            let lj = &t.lut[j];
            llr[c * m + j] = w * (lj[i] + fr * (lj[i + 1] - lj[i]));
        }
    }
}

// ------------------------------------------------------------------------------ interleavers

/// Symbol interleaver permutation H(q), q = 0..data carriers (4K: table F.1).
pub fn symbol_permutation(mode: u8) -> &'static [usize] {
    static T: OnceLock<[Vec<usize>; 3]> = OnceLock::new();
    let t = T.get_or_init(|| {
        [
            build_perm(MODE_2K),
            build_perm(MODE_8K),
            build_perm(MODE_4K),
        ]
    });
    &t[(mode as usize).min(2)]
}

fn build_perm(mode: u8) -> Vec<usize> {
    const P2K: [u32; 10] = [4, 3, 9, 6, 2, 8, 1, 5, 7, 0];
    const P4K: [u32; 11] = [6, 3, 0, 9, 4, 2, 1, 8, 5, 10, 7];
    const P8K: [u32; 12] = [7, 1, 4, 2, 9, 6, 8, 10, 0, 3, 11, 5];
    let m_max = fft_n(mode);
    let n_max = data_carriers(mode);
    let (nr, bp): (u32, &[u32]) = match mode {
        MODE_8K => (13, &P8K),
        MODE_4K => (12, &P4K),
        _ => (11, &P2K),
    };
    let mut h = Vec::with_capacity(n_max);
    let mut reg: u32 = 1;
    let mask = (1u32 << nr) - 1;
    for i in 0..m_max {
        let mut r = 0u32;
        if i >= 2 {
            if i > 2 {
                let nb = match mode {
                    MODE_8K => (reg ^ (reg >> 1) ^ (reg >> 4) ^ (reg >> 6)) & 1,
                    MODE_4K => (reg ^ (reg >> 2)) & 1,
                    _ => (reg ^ (reg >> 3)) & 1,
                };
                reg = ((reg >> 1) | (nb << (nr - 2))) & mask;
            }
            r = reg;
        }
        let mut nrv = 0u32;
        for (k, &b) in bp.iter().enumerate().take(nr as usize - 1) {
            nrv |= ((r >> k) & 1) << b;
        }
        let v = (((i % 2) as u32) << (nr - 1)) + nrv;
        if (v as usize) < n_max {
            h.push(v as usize);
        }
    }
    h
}

/// Undo the symbol interleaver on cells and their noise values (`odd`: odd symbol / block).
pub fn symbol_deinterleave(
    mode: u8,
    odd: bool,
    input: &[C32],
    n0in: &[f32],
    out: &mut [C32],
    n0out: &mut [f32],
) {
    let h = symbol_permutation(mode);
    if odd {
        for (q, &hq) in h.iter().enumerate() {
            out[hq] = input[q];
            n0out[hq] = n0in[q];
        }
    } else {
        for (q, &hq) in h.iter().enumerate() {
            out[q] = input[hq];
            n0out[q] = n0in[hq];
        }
    }
}

const BRANCH_OFF: [usize; 6] = [0, 63, 105, 42, 21, 84];

fn bit_branch(k: usize, v: usize) -> usize {
    (k / (v / 2)) + 2 * (k % (v / 2))
}

/// Bit interleaver (126-word blocks), transmit side: coded bits (one per byte) -> v-bit words.
pub fn bit_interleave(coded: &[u8], modulation: u8) -> Vec<u8> {
    let v = bits_per_cell(modulation);
    let nw = coded.len() / v;
    // branch e takes bit k of every word where e = bit_branch(k)
    let mut kk_of = [0usize; 6];
    for k in 0..v {
        kk_of[bit_branch(k, v)] = k;
    }
    let mut words = vec![0u8; nw];
    let mut b = 0;
    while b + 126 <= nw {
        for w in 0..126 {
            let mut val = 0u8;
            for (e, &kk) in kk_of.iter().enumerate().take(v) {
                let src = b + (w + BRANCH_OFF[e]) % 126;
                val = (val << 1) | (coded[src * v + kk] & 1);
            }
            words[b + w] = val;
        }
        b += 126;
    }
    words.truncate(nw / 126 * 126);
    words
}

/// Undo the bit interleaver on the LLRs of `words` words (demapper order in, coded order out).
pub fn bit_deinterleave(input: &[f32], modulation: u8, words: usize, out: &mut [f32]) {
    let v = bits_per_cell(modulation);
    let blocks = words / 126;
    for (o, x) in out
        .chunks_exact_mut(126 * v)
        .zip(input.chunks_exact(126 * v))
        .take(blocks)
    {
        for k in 0..v {
            let e = bit_branch(k, v);
            // word i takes its bit from word i - offset, round the block
            let from = x[e..].iter().step_by(v);
            let from = from.clone().skip(126 - BRANCH_OFF[e]).chain(from);
            for (o, &b) in o[k..].iter_mut().step_by(v).zip(from) {
                *o = b;
            }
        }
    }
}

// ------------------------------------------------------------------------------ outer coding

/// Energy dispersal sequence: byte k (1..187) of packet g (0..7) of a group of eight.
fn dispersal() -> &'static [[u8; 188]; 8] {
    static D: OnceLock<[[u8; 188]; 8]> = OnceLock::new();
    D.get_or_init(|| {
        let mut d = [[0u8; 188]; 8];
        let mut reg: u32 = 0xA9;
        let mut clock8 = || {
            let mut res = 0u32;
            for _ in 0..8 {
                let fb = ((reg >> 13) ^ (reg >> 14)) & 1;
                reg = ((reg << 1) | fb) & 0x7FFF;
                res = (res << 1) | fb;
            }
            res as u8
        };
        for g in d.iter_mut() {
            for b in g.iter_mut().skip(1) {
                *b = clock8();
            }
            clock8(); // runs over the next packet's sync byte
        }
        d
    })
}

/// Energy dispersal of whole groups (transmit): packet p of the stream is packet p % 8 of its group.
pub fn scramble(ts: &[u8], out: &mut [u8]) {
    let d = dispersal();
    for (p, (i, o)) in ts
        .chunks_exact(188)
        .zip(out.chunks_exact_mut(188))
        .enumerate()
    {
        let q = &d[p % 8];
        o[0] = if p % 8 == 0 { 0xB8 } else { 0x47 };
        for k in 1..188 {
            o[k] = i[k] ^ q[k];
        }
    }
}

/// De-randomise one packet that is packet `g` of its group of eight.
pub fn descramble_packet(pkt: &mut [u8], g: usize) {
    let q = &dispersal()[g & 7];
    pkt[0] = 0x47;
    for k in 1..188 {
        pkt[k] ^= q[k];
    }
}

/// Forney convolutional interleaver, I = 12, M = 17 (de-interleaver when `inverse`).
#[derive(Clone)]
pub struct ConvInterleaver {
    fifo: Vec<std::collections::VecDeque<u8>>,
}

impl ConvInterleaver {
    /// New (de-)interleaver with zeroed delay lines.
    pub fn new(inverse: bool) -> Self {
        let fifo = (0..12)
            .map(|j| {
                let d = 17 * if inverse { 11 - j } else { j };
                std::collections::VecDeque::from(vec![0u8; d])
            })
            .collect();
        Self { fifo }
    }

    /// Processes `input` (a multiple of 12 bytes, branch 0 first).
    pub fn process(&mut self, input: &[u8], out: &mut [u8]) {
        for (i, (&x, o)) in input.iter().zip(out.iter_mut()).enumerate() {
            let f = &mut self.fifo[i % 12];
            if f.is_empty() {
                *o = x;
            } else {
                f.push_back(x);
                *o = f.pop_front().unwrap_or(0);
            }
        }
    }
}

/// Puncturing patterns per input step: bit0 = X kept, bit1 = Y kept.
const PUNCT: [[u8; 7]; 5] = [
    [3, 0, 0, 0, 0, 0, 0],
    [3, 2, 0, 0, 0, 0, 0],
    [3, 2, 1, 0, 0, 0, 0],
    [3, 2, 1, 2, 1, 0, 0],
    [3, 2, 2, 2, 1, 2, 1],
];
const PUNCT_LEN: [usize; 5] = [1, 2, 3, 5, 7];

/// Puncturing period (input steps) of a code rate.
pub fn punct_len(rate: u8) -> usize {
    PUNCT_LEN[(rate as usize).min(4)]
}

/// Convolutional encoder (171, 133) with puncturing (transmit side).
pub struct InnerEncoder {
    rate: u8,
    reg: u32,
    step: usize,
}

impl InnerEncoder {
    /// New encoder for a code rate.
    pub fn new(rate: u8) -> Self {
        Self {
            rate: rate.min(4),
            reg: 0,
            step: 0,
        }
    }

    /// Info bits (one per byte) -> punctured coded bits (one per byte).
    pub fn encode(&mut self, bits: &[u8], coded: &mut Vec<u8>) {
        let k = PUNCT_LEN[self.rate as usize];
        for &b in bits {
            self.reg |= u32::from(b & 1) << 7;
            self.reg >>= 1;
            let r = self.reg & 127;
            let x = ((r & 0x79).count_ones() & 1) as u8;
            let y = ((r & 0x5B).count_ones() & 1) as u8;
            let pat = PUNCT[self.rate as usize][self.step % k];
            self.step += 1;
            if pat & 1 != 0 {
                coded.push(x);
            }
            if pat & 2 != 0 {
                coded.push(y);
            }
        }
    }
}

/// Depuncture LLRs (> 0 = bit 0) of a code rate into (x, y) soft pairs; `phase` rotates the
/// pattern. `llr * scale` is rounded and limited to +-127.
pub fn depuncture(llr: &[f32], rate: u8, phase: usize, scale: f32, soft: &mut Vec<i8>) {
    let r = (rate as usize).min(4);
    let k = PUNCT_LEN[r];
    soft.clear();
    soft.reserve(llr.len() * 2);
    let q = |v: f32| -> i8 {
        let v = (v * scale).clamp(-127.0, 127.0);
        (v + if v < 0.0 { -0.5 } else { 0.5 }) as i8
    };
    let mut i = 0;
    let mut step = phase % k;
    while i < llr.len() {
        let pat = PUNCT[r][step];
        let mut x = 0i8;
        let mut y = 0i8;
        if pat & 1 != 0 {
            x = q(llr[i]);
            i += 1;
        }
        if pat & 2 != 0 {
            if i >= llr.len() {
                break;
            }
            y = q(llr[i]);
            i += 1;
        }
        soft.push(x);
        soft.push(y);
        step += 1;
        if step == k {
            step = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permutation_is_a_permutation() {
        for mode in [MODE_2K, MODE_8K, MODE_4K] {
            let h = symbol_permutation(mode);
            assert_eq!(h.len(), data_carriers(mode));
            let mut seen = vec![false; h.len()];
            for &x in h {
                assert!(!seen[x]);
                seen[x] = true;
            }
        }
    }

    #[test]
    fn bit_interleaver_roundtrip() {
        for m in [QPSK, QAM16, QAM64] {
            let v = bits_per_cell(m);
            let coded: Vec<u8> = (0..126 * v * 3)
                .map(|i| ((i * 7 + i / 5) % 3 == 0) as u8)
                .collect();
            let words = bit_interleave(&coded, m);
            // words -> "LLRs" in demapper order: +1 for bit 0, -1 for bit 1
            let mut llr = vec![0f32; words.len() * v];
            for (c, &w) in words.iter().enumerate() {
                for j in 0..v {
                    llr[c * v + j] = if (w >> (v - 1 - j)) & 1 == 1 {
                        -1.0
                    } else {
                        1.0
                    };
                }
            }
            let mut out = vec![0f32; llr.len()];
            bit_deinterleave(&llr, m, words.len(), &mut out);
            let back: Vec<u8> = out.iter().map(|&x| (x < 0.0) as u8).collect();
            assert_eq!(back, coded, "mod {m}");
        }
    }

    #[test]
    fn demap_recovers_labels() {
        for m in [QPSK, QAM16, QAM64] {
            let pts = constellation(m, 0);
            let v = bits_per_cell(m);
            let n0 = vec![0.01f32; pts.len()];
            let mut llr = vec![0f32; pts.len() * v];
            demap(&pts, &n0, m, 0, &mut llr);
            for (w, _) in pts.iter().enumerate() {
                for j in 0..v {
                    let bit = (w >> (v - 1 - j)) & 1;
                    assert_eq!(llr[w * v + j] < 0.0, bit == 1, "mod {m} word {w} bit {j}");
                }
            }
        }
    }

    #[test]
    fn conv_interleaver_roundtrip() {
        let mut a = ConvInterleaver::new(false);
        let mut b = ConvInterleaver::new(true);
        let data: Vec<u8> = (0..204 * 20).map(|i| (i * 31 % 251) as u8).collect();
        let mut x = vec![0u8; data.len()];
        let mut y = vec![0u8; data.len()];
        a.process(&data, &mut x);
        b.process(&x, &mut y);
        // total delay 11 * 17 * 12 bytes
        let d = 11 * 17 * 12;
        assert_eq!(&y[d..], &data[..data.len() - d]);
    }
}
