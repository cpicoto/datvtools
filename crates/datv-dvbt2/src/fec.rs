// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Kristijonas Adomaitis and OnAir contributors; cpicoto (tezuka_fw DVB-T2)
// Rust port for datvrepeater (C) 2026 cpicoto. Based on OnAir by Kristijonas Adomaitis - https://on-air.dev

//! The DVB-T2 data path of 16200-bit frames (EN 302 755 clause 6): BCH, LDPC, bit interleaver,
//! constellations with rotation and cyclic Q delay, cell and time interleaver, BB framing.
//! Ported from the T2 library of tezuka_fw's `app/zynqrx` (`t2fec.cpp`, itself OnAir's
//! `core/src/t2/t2fec.cpp`); the LDPC decoder is a layered sum-product over the
//! quasi-cyclic structure, like OnAir's `decodeFast`.

use crate::tables::*;
use rustfft::num_complex::Complex32 as C32;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Codeword length of a short FEC frame.
pub const N_LDPC: usize = 16200;

/// Coding of a PLP.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct PlpFec {
    /// PLP_COD: 0 1/2, 1 3/5, 2 2/3, 3 3/4, 4 4/5, 5 5/6, 6 1/3, 7 2/5.
    pub rate: u8,
    /// PLP_MOD: 0 QPSK, 1 16-QAM, 2 64-QAM, 3 256-QAM.
    pub modulation: u8,
    /// Rotated constellation with cyclic Q delay.
    pub rotation: bool,
}

const SHORT_K: [usize; 8] = [7200, 9720, 10800, 11880, 12600, 13320, 5400, 6480];
const SHORT_KBCH: [usize; 8] = [7032, 9552, 10632, 11712, 12432, 13152, 5232, 6312];
const SHORT_Q: [usize; 8] = [25, 18, 15, 12, 10, 8, 30, 27];

impl PlpFec {
    /// LDPC information bits.
    pub fn k_ldpc(&self) -> usize {
        SHORT_K[self.rate as usize]
    }
    /// BCH information bits (the BB frame).
    pub fn k_bch(&self) -> usize {
        SHORT_KBCH[self.rate as usize]
    }
    /// LDPC parity bits / 360.
    pub fn q(&self) -> usize {
        SHORT_Q[self.rate as usize]
    }
    pub fn bits_per_cell(&self) -> usize {
        2 * (self.modulation as usize + 1)
    }
    pub fn cells_per_block(&self) -> usize {
        N_LDPC / self.bits_per_cell()
    }
    pub fn valid(&self) -> bool {
        self.rate < 8 && self.modulation < 4
    }
}

/// Name of a PLP_COD value.
pub fn rate_name(r: u8) -> &'static str {
    ["1/2", "3/5", "2/3", "3/4", "4/5", "5/6", "1/3", "2/5"]
        .get(r as usize)
        .copied()
        .unwrap_or("?")
}

/// Name of a PLP_MOD value.
pub fn mod_name(m: u8) -> &'static str {
    ["QPSK", "16-QAM", "64-QAM", "256-QAM"]
        .get(m as usize)
        .copied()
        .unwrap_or("?")
}

// ============================================================================ BCH

/// The t = 12 BCH code of 16200-bit frames (GF(2^14), 168 parity bits), shortened to any length.
pub struct Bch {
    g: [u64; 3], // generator without its x^168 term, bit i = coefficient of x^i
    exp: Vec<u16>,
    log: Vec<u16>,
}

pub const BCH_PARITY: usize = 168;
const BCH_M: usize = 14;
const BCH_T: usize = 12;
const BCH_N: usize = (1 << BCH_M) - 1;

impl Default for Bch {
    fn default() -> Self {
        Self::new()
    }
}

impl Bch {
    pub fn new() -> Self {
        let mut exp = vec![0u16; 2 * BCH_N + 2];
        let mut log = vec![0u16; BCH_N + 1];
        let mut x: u32 = 1;
        for i in 0..BCH_N {
            exp[i] = x as u16;
            log[x as usize] = i as u16;
            x <<= 1;
            if x & (1 << BCH_M) != 0 {
                x ^= 0x402B;
            }
        }
        for i in BCH_N..2 * BCH_N + 2 {
            exp[i] = exp[i - BCH_N];
        }
        let mut g = vec![1u8];
        for p in BCH_SHORT_POLYS.iter() {
            let mut out = vec![0u8; g.len() + p.len() - 1];
            for (i, &gi) in g.iter().enumerate() {
                if gi != 0 {
                    for (j, &pj) in p.iter().enumerate() {
                        out[i + j] ^= pj;
                    }
                }
            }
            g = out;
        }
        debug_assert_eq!(g.len(), BCH_PARITY + 1);
        let mut gw = [0u64; 3];
        for (i, &v) in g.iter().take(BCH_PARITY).enumerate() {
            if v != 0 {
                gw[i >> 6] |= 1u64 << (i & 63);
            }
        }
        Self { g: gw, exp, log }
    }

    #[inline]
    fn shift(r: &mut [u64; 3], bit: u64) -> u64 {
        let top = (r[2] >> 39) & 1;
        r[2] = ((r[2] << 1) | (r[1] >> 63)) & ((1u64 << 40) - 1);
        r[1] = (r[1] << 1) | (r[0] >> 63);
        r[0] = (r[0] << 1) | bit;
        top
    }

    /// Systematic encoding: `bits[..k]` in (one bit per byte), parity written to `bits[k..k+168]`.
    pub fn encode(&self, bits: &mut [u8], k: usize) {
        let mut r = [0u64; 3];
        for i in 0..k {
            let top = Self::shift(&mut r, 0);
            if (bits[i] as u64 ^ top) != 0 {
                for w in 0..3 {
                    r[w] ^= self.g[w];
                }
            }
        }
        for i in 0..BCH_PARITY {
            bits[k + i] = Self::shift(&mut r, 0) as u8;
        }
    }

    fn remainder(&self, bits: &[u8]) -> [u64; 3] {
        let mut r = [0u64; 3];
        for &b in bits {
            if Self::shift(&mut r, b as u64 & 1) != 0 {
                for w in 0..3 {
                    r[w] ^= self.g[w];
                }
            }
        }
        r
    }

    #[inline]
    fn mul(&self, a: usize, b: usize) -> usize {
        if a == 0 || b == 0 {
            0
        } else {
            self.exp[self.log[a] as usize + self.log[b] as usize] as usize
        }
    }

    /// Corrects up to 12 errors in place in a codeword (message + parity, one bit per byte).
    /// Returns the number of bits corrected, or `None` when the word cannot be corrected.
    pub fn decode(&self, bits: &mut [u8]) -> Option<usize> {
        let n = bits.len();
        let rem = self.remainder(bits);
        if rem == [0, 0, 0] {
            return Some(0);
        }
        let mut s = [0usize; 2 * BCH_T + 1];
        for (j, sj) in s.iter_mut().enumerate().skip(1) {
            let mut acc = 0usize;
            let mut e = 0usize;
            for i in 0..BCH_PARITY {
                if (rem[i >> 6] >> (i & 63)) & 1 != 0 {
                    acc ^= self.exp[e] as usize;
                }
                e += j;
                if e >= BCH_N {
                    e -= BCH_N;
                }
            }
            *sj = acc;
        }
        // Berlekamp-Massey
        let mut c = [0usize; 2 * BCH_T + 2];
        let mut b = [0usize; 2 * BCH_T + 2];
        c[0] = 1;
        b[0] = 1;
        let (mut l, mut mm, mut bb) = (0usize, 1usize, 1usize);
        for nn in 0..2 * BCH_T {
            let mut d = s[nn + 1];
            for i in 1..=l {
                d ^= self.mul(c[i], s[nn + 1 - i]);
            }
            if d == 0 {
                mm += 1;
                continue;
            }
            let t = c;
            let coef = self.mul(d, self.exp[BCH_N - self.log[bb] as usize] as usize);
            for i in 0..c.len() {
                if i + mm < c.len() && b[i] != 0 {
                    c[i + mm] ^= self.mul(coef, b[i]);
                }
            }
            if 2 * l <= nn {
                l = nn + 1 - l;
                b = t;
                bb = d;
                mm = 1;
            } else {
                mm += 1;
            }
        }
        if l > BCH_T {
            return None;
        }
        // Chien search: error at power p iff C(alpha^-p) == 0
        let mut term = [0i64; 2 * BCH_T + 2];
        let mut step = [0i64; 2 * BCH_T + 2];
        let mut terms = 0;
        for i in 1..=l {
            if c[i] != 0 {
                term[terms] = self.log[c[i]] as i64;
                step[terms] = i as i64;
                terms += 1;
            }
        }
        let mut pos = Vec::with_capacity(l);
        for p in 0..n {
            if pos.len() >= l {
                break;
            }
            let mut acc = c[0];
            for i in 0..terms {
                acc ^= self.exp[term[i] as usize] as usize;
                let e = term[i] - step[i];
                term[i] = if e < 0 { e + BCH_N as i64 } else { e };
            }
            if acc == 0 {
                pos.push(p);
            }
        }
        if pos.len() != l {
            return None;
        }
        for p in pos {
            bits[n - 1 - p] ^= 1;
        }
        Some(l)
    }
}

// ============================================================================ LDPC

/// One 16200-bit IRA LDPC code, with the quasi-cyclic layer structure its decoder walks.
pub struct Ldpc {
    k: usize,
    m: usize,
    q: usize,
    /// Encoder: per information group, its parity addresses.
    groups: Vec<Vec<u16>>,
    /// Layer r (checks r + q t, t = 0..360): (information group, cyclic shift) of each connection.
    layers: Vec<Vec<(u16, u16)>>,
}

/// Bits per group of the quasi-cyclic structure.
pub const GROUP: usize = 360;

impl Ldpc {
    pub fn new(table: &LdpcTable, k: usize) -> Self {
        let m = N_LDPC - k;
        let q = m / GROUP;
        let mut groups = Vec::with_capacity(table.rows);
        let mut layers = vec![Vec::new(); q];
        for r in 0..table.rows {
            let row = &table.data[r * table.cols..(r + 1) * table.cols];
            let cnt = row[0] as usize;
            let addrs: Vec<u16> = row[1..1 + cnt].to_vec();
            for &a in &addrs {
                let a = a as usize;
                layers[a % q].push((r as u16, (a / q) as u16));
            }
            groups.push(addrs);
        }
        debug_assert_eq!(groups.len() * GROUP, k);
        Self {
            k,
            m,
            q,
            groups,
            layers,
        }
    }

    pub fn k(&self) -> usize {
        self.k
    }

    /// Systematic encoding: `cw[..k]` in, `cw[k..16200]` out (one bit per byte).
    pub fn encode(&self, cw: &mut [u8]) {
        let (k, m, q) = (self.k, self.m, self.q);
        let (info, p) = cw.split_at_mut(k);
        p[..m].fill(0);
        for (g, addrs) in self.groups.iter().enumerate() {
            for n in 0..GROUP {
                if info[g * GROUP + n] == 0 {
                    continue;
                }
                for &a in addrs {
                    p[(a as usize + n * q) % m] ^= 1;
                }
            }
        }
        for j in 1..m {
            p[j] ^= p[j - 1];
        }
    }

    /// Layered sum-product decoding. `llr` in codeword order (positive = bit 0),
    /// `hard` receives the 16200 decided bits. Returns (all checks satisfied, iterations).
    ///
    /// The 360 checks of a layer (r + q t, t = 0..360) share no variable, so a layer is worked
    /// on as 360 lanes at once: every information connection is a cyclic shift of one group.
    ///
    /// The check nodes are a close approximation of sum-product (known as A-min*): the weakest
    /// connection gets the magnitude of all others together, every other one that of all with its
    /// own, which is a little too careful. All of them exact gain 0.01 to 0.05 dB and need 1.3 to
    /// 2 times as long.
    pub fn decode(
        &self,
        llr: &[f32],
        max_iter: usize,
        w: &mut LdpcWork,
        hard: &mut [u8],
    ) -> (bool, usize) {
        let (k, q) = (self.k, self.q);
        w.prepare(self);
        for (g, lane) in w.inf.iter_mut().enumerate() {
            lane.copy_from_slice(&llr[g * GROUP..(g + 1) * GROUP]);
        }
        for (r, lane) in w.par.iter_mut().enumerate() {
            for (t, v) in lane.iter_mut().enumerate() {
                *v = llr[k + r + q * t];
            }
        }
        for m in w.msg.iter_mut() {
            m.fill(0.0);
        }
        const BIG: f32 = 1e30;
        const SIGN: u32 = 0x8000_0000;
        let mut ok = false;
        let mut iters = 0;
        let mut last_sure = 0f32;
        for it in 0..max_iter {
            iters = it + 1;
            let mut mbase = 0usize;
            for r in 0..q {
                let conns = &self.layers[r];
                let ni = conns.len();
                let nc = ni + 2;
                let msgs = &mut w.msg[mbase..mbase + nc];
                // gather Q = posterior - old message
                for (j, &(g, s)) in conns.iter().enumerate() {
                    let (src, s) = (&w.inf[g as usize], s as usize);
                    let (qv, old) = (&mut w.qv[j], &msgs[j]);
                    // lane t takes information bit (t - s) mod 360 of the group
                    for ((o, &x), &m) in qv[s..].iter_mut().zip(&src[..GROUP - s]).zip(&old[s..]) {
                        *o = x - m;
                    }
                    for ((o, &x), &m) in qv[..s].iter_mut().zip(&src[GROUP - s..]).zip(&old[..s]) {
                        *o = x - m;
                    }
                }
                for ((o, &x), &m) in w.qv[ni]
                    .iter_mut()
                    .zip(w.par[r].iter())
                    .zip(msgs[ni].iter())
                {
                    *o = x - m;
                }
                {
                    let (qv, old) = (&mut w.qv[ni + 1], &msgs[ni + 1]);
                    if r > 0 {
                        for ((o, &x), &m) in qv.iter_mut().zip(w.par[r - 1].iter()).zip(old.iter())
                        {
                            *o = x - m;
                        }
                    } else {
                        qv[0] = BIG;
                        for ((o, &x), &m) in qv[1..]
                            .iter_mut()
                            .zip(w.par[q - 1][..GROUP - 1].iter())
                            .zip(old[1..].iter())
                        {
                            *o = x - m;
                        }
                    }
                }
                // over the connections: the weakest (m1, arg), the rest together (m2) and the sign
                let (m1, m2, arg, sx) = (&mut w.min1, &mut w.min2, &mut w.arg, &mut w.sx);
                m1.fill(BIG);
                m2.fill(BIG);
                arg.fill(0);
                sx.fill(0);
                for (j, qv) in w.qv[..nc].iter().enumerate() {
                    let jj = j as u32;
                    for ((((&x, lo), hi), ag), sg) in qv
                        .iter()
                        .zip(m1.iter_mut())
                        .zip(m2.iter_mut())
                        .zip(arg.iter_mut())
                        .zip(sx.iter_mut())
                    {
                        let a = x.abs();
                        let l = *lo;
                        *hi = join(*hi, l.max(a));
                        *ag = if a < l { jj } else { *ag };
                        *lo = l.min(a);
                        *sg ^= x.to_bits() & SIGN;
                    }
                }
                // m2: all connections but the weakest, for the weakest; m1: all, for the others
                for (a, b) in m1.iter_mut().zip(m2.iter()) {
                    *a = join(*a, *b);
                }
                // new messages, and in post the change of each
                for (j, ((qv, msg), post)) in w.qv[..nc]
                    .iter()
                    .zip(msgs.iter_mut())
                    .zip(w.post.iter_mut())
                    .enumerate()
                {
                    let jj = j as u32;
                    for ((((((&x, m), p), &lo), &hi), &ag), &sg) in qv
                        .iter()
                        .zip(msg.iter_mut())
                        .zip(post.iter_mut())
                        .zip(m1.iter())
                        .zip(m2.iter())
                        .zip(arg.iter())
                        .zip(sx.iter())
                    {
                        let mag = if ag == jj { hi } else { lo };
                        let v = f32::from_bits(mag.to_bits() | ((sg ^ x.to_bits()) & SIGN));
                        // the change of this message: a group can appear twice in one
                        // layer (with different shifts), so posteriors are updated by
                        // adding each connection's change, never overwritten
                        *p = v - *m;
                        *m = v;
                    }
                }
                // scatter
                for (j, &(g, s)) in conns.iter().enumerate() {
                    let (dst, s, dv) = (&mut w.inf[g as usize], s as usize, &w.post[j]);
                    for (o, &d) in dst[..GROUP - s].iter_mut().zip(&dv[s..]) {
                        *o += d;
                    }
                    for (o, &d) in dst[GROUP - s..].iter_mut().zip(&dv[..s]) {
                        *o += d;
                    }
                }
                for (o, &d) in w.par[r].iter_mut().zip(w.post[ni].iter()) {
                    *o += d;
                }
                if r > 0 {
                    for (o, &d) in w.par[r - 1].iter_mut().zip(w.post[ni + 1].iter()) {
                        *o += d;
                    }
                } else {
                    for (o, &d) in w.par[q - 1][..GROUP - 1]
                        .iter_mut()
                        .zip(w.post[ni + 1][1..].iter())
                    {
                        *o += d;
                    }
                }
                mbase += nc;
            }
            if self.syndrome_ok(w) {
                ok = true;
                break;
            }
            // a hopeless block: the bits it is sure of are no longer getting more
            if it >= 19 && it % 5 == 4 {
                let sure = w.inf.iter().flatten().filter(|v| v.abs() > 6.0).count();
                if sure as f32 <= last_sure * 1.01 {
                    break;
                }
                last_sure = sure as f32;
            }
        }
        for (g, lane) in w.inf.iter().enumerate() {
            for (h, &v) in hard[g * GROUP..(g + 1) * GROUP].iter_mut().zip(lane.iter()) {
                *h = (v < 0.0) as u8;
            }
        }
        for (r, lane) in w.par.iter().enumerate() {
            for (t, &v) in lane.iter().enumerate() {
                hard[k + r + q * t] = (v < 0.0) as u8;
            }
        }
        (ok, iters)
    }

    fn syndrome_ok(&self, w: &mut LdpcWork) -> bool {
        const SIGN: u32 = 0x8000_0000;
        let q = self.q;
        let acc = &mut w.sx;
        for r in 0..q {
            for (a, &v) in acc.iter_mut().zip(w.par[r].iter()) {
                *a = v.to_bits() & SIGN;
            }
            if r > 0 {
                for (a, &v) in acc.iter_mut().zip(w.par[r - 1].iter()) {
                    *a ^= v.to_bits() & SIGN;
                }
            } else {
                for (a, &v) in acc[1..].iter_mut().zip(w.par[q - 1][..GROUP - 1].iter()) {
                    *a ^= v.to_bits() & SIGN;
                }
            }
            for &(g, s) in &self.layers[r] {
                let (src, s) = (&w.inf[g as usize], s as usize);
                for (a, &v) in acc[s..].iter_mut().zip(&src[..GROUP - s]) {
                    *a ^= v.to_bits() & SIGN;
                }
                for (a, &v) in acc[..s].iter_mut().zip(&src[GROUP - s..]) {
                    *a ^= v.to_bits() & SIGN;
                }
            }
            if acc.iter().fold(0u32, |o, &a| o | a) != 0 {
                return false;
            }
        }
        true
    }
}

type Lane = [f32; GROUP];

/// ln(1 + e^-x) for x >= 0, close enough and without a call.
#[inline(always)]
fn soft(x: f32) -> f32 {
    let t = (1.0 - x * (1.0 / 6.0)).max(0.0);
    let t = t * t;
    std::f32::consts::LN_2 * t * t
}

/// The magnitude two connections give together (the box-plus of positive values).
#[inline(always)]
fn join(a: f32, b: f32) -> f32 {
    (a.min(b) + soft(a + b) - soft((a - b).abs())).max(0.0)
}

/// Buffers of the LDPC decoder, kept between blocks.
pub struct LdpcWork {
    inf: Vec<Lane>,
    par: Vec<Lane>,
    msg: Vec<Lane>,
    qv: Vec<Lane>,
    post: Vec<Lane>,
    min1: Lane,
    min2: Lane,
    arg: [u32; GROUP],
    sx: [u32; GROUP],
}

impl Default for LdpcWork {
    fn default() -> Self {
        Self {
            inf: Vec::new(),
            par: Vec::new(),
            msg: Vec::new(),
            qv: Vec::new(),
            post: Vec::new(),
            min1: [0.0; GROUP],
            min2: [0.0; GROUP],
            arg: [0; GROUP],
            sx: [0; GROUP],
        }
    }
}

impl LdpcWork {
    fn prepare(&mut self, c: &Ldpc) {
        let maxc = c.layers.iter().map(|l| l.len()).max().unwrap_or(0) + 2;
        let edges: usize = c.layers.iter().map(|l| l.len() + 2).sum();
        self.inf.resize(c.k / GROUP, [0.0; GROUP]);
        self.par.resize(c.q, [0.0; GROUP]);
        self.msg.resize(edges, [0.0; GROUP]);
        self.qv.resize(maxc, [0.0; GROUP]);
        self.post.resize(maxc, [0.0; GROUP]);
    }
}

// ============================================================================ bit interleaver

/// `map[p]` = index in the LDPC codeword of the bit carried by label bit p
/// (p = cell * bits_per_cell + position, position 0 = MSB of the label).
pub fn bit_interleaver_map(f: &PlpFec) -> Vec<usize> {
    let n = N_LDPC;
    let kl = f.k_ldpc();
    let q = f.q();
    let mut tu: Vec<usize> = (0..n).collect();
    for t in 0..q {
        for s in 0..GROUP {
            tu[kl + GROUP * t + s] = kl + q * s + t;
        }
    }
    if f.modulation == 0 {
        if f.rate == 6 || f.rate == 7 {
            return tu;
        }
        return (0..n).collect();
    }
    let (twist, mux, cols): (&[usize], &[usize], usize) = match f.modulation {
        1 => (
            &TWIST16S,
            match f.rate {
                6 => &MUX16_13,
                7 => &MUX16_25,
                _ => &MUX16,
            },
            8,
        ),
        2 => (
            &TWIST64S,
            match f.rate {
                6 => &MUX64_13,
                7 => &MUX64_25,
                _ => &MUX64,
            },
            12,
        ),
        _ => (
            &TWIST256S,
            match f.rate {
                6 => &MUX256S_13,
                7 => &MUX256S_25,
                _ => &MUX256S,
            },
            8,
        ),
    };
    let rows = n / cols;
    let mut tv = vec![0usize; n];
    let mut idx = 0;
    for col in 0..cols {
        let mut offset = twist[col];
        for _ in 0..rows {
            tv[offset + rows * col] = tu[idx];
            idx += 1;
            offset = (offset + 1) % rows;
        }
    }
    idx = 0;
    for j in 0..rows {
        for c in 0..cols {
            tu[idx] = tv[rows * c + j];
            idx += 1;
        }
    }
    let mut out = vec![0usize; n];
    let mut o = 0;
    for g in 0..n / cols {
        for e in 0..cols {
            out[o] = tu[g * cols + mux[e]];
            o += 1;
        }
    }
    out
}

// ============================================================================ constellations

const ROT_DEG: [f64; 4] = [29.0, 16.8, 8.6, 3.576334375];

fn const_table(m: u8) -> (&'static [[i8; 2]], f64) {
    match m {
        0 => (&CONST_QPSK, 2f64.sqrt()),
        1 => (&CONST_QAM_16, 10f64.sqrt()),
        2 => (&CONST_QAM_64, 42f64.sqrt()),
        _ => (&CONST_QAM_256, 170f64.sqrt()),
    }
}

/// Constellation point of a label, unit mean power, rotated when asked.
pub fn qam_point(m: u8, rotated: bool, label: usize) -> C32 {
    let (t, norm) = const_table(m);
    let (re, im) = (t[label][0] as f64 / norm, t[label][1] as f64 / norm);
    if rotated {
        let a = ROT_DEG[m as usize].to_radians();
        let (c, s) = (a.cos(), a.sin());
        C32::new((re * c - im * s) as f32, (re * s + im * c) as f32)
    } else {
        C32::new(re as f32, im as f32)
    }
}

/// Cells of one FEC block from its labels (with the cyclic Q delay when rotated).
pub fn qam_map_block(f: &PlpFec, labels: &[u16], cells: &mut Vec<C32>) {
    let n = labels.len();
    cells.clear();
    if !f.rotation {
        cells.extend(
            labels
                .iter()
                .map(|&l| qam_point(f.modulation, false, l as usize)),
        );
        return;
    }
    for j in 0..n {
        let a = qam_point(f.modulation, true, labels[j] as usize);
        let b = qam_point(f.modulation, true, labels[(j + n - 1) % n] as usize);
        cells.push(C32::new(a.re, b.im));
    }
}

/// The separable view of a square constellation: which label bits move each axis, the levels.
pub struct AxisMap {
    bits_per_axis: usize,
    re_bits: Vec<usize>,
    im_bits: Vec<usize>,
    /// Points on the real and on the imaginary axis, by the label bits that move it.
    levels: (Vec<f32>, Vec<f32>),
    /// The tables made so far, by noise step ([`Q_MIN`] to [`Q_MAX`]).
    tables: Mutex<HashMap<i32, Arc<AxisLut>>>,
    range: f32,
    scale: f32,
}

const LUT_G: usize = 2048;

impl AxisMap {
    pub fn new(m: u8) -> Self {
        let bits = 2 * (m as usize + 1);
        let pts = 1usize << bits;
        let pl: Vec<C32> = (0..pts).map(|p| qam_point(m, false, p)).collect();
        let (mut re_bits, mut im_bits) = (Vec::new(), Vec::new());
        for b in 0..bits {
            let sh = bits - 1 - b;
            let mut moves_re = false;
            for p in 0..pts {
                let o = p ^ (1 << sh);
                if (pl[p].re - pl[o].re).abs() > 1e-6 {
                    moves_re = true;
                }
            }
            if moves_re {
                re_bits.push(b)
            } else {
                im_bits.push(b)
            }
        }
        let bpa = bits / 2;
        let l = 1 << bpa;
        let (mut re_level, mut im_level) = (vec![0f32; l], vec![0f32; l]);

        for p in 0..pts {
            let (mut ri, mut ii) = (0, 0);
            for &b in &re_bits {
                ri = (ri << 1) | ((p >> (bits - 1 - b)) & 1);
            }
            for &b in &im_bits {
                ii = (ii << 1) | ((p >> (bits - 1 - b)) & 1);
            }
            re_level[ri] = pl[p].re;
            im_level[ii] = pl[p].im;
        }
        let mx = re_level
            .iter()
            .chain(&im_level)
            .fold(0f32, |m, v| m.max(v.abs()));
        let range = mx + 1.0;
        let scale = LUT_G as f32 / (2.0 * range);
        Self {
            levels: (re_level, im_level),
            tables: Default::default(),
            bits_per_axis: bpa,
            range,
            scale,
            re_bits,
            im_bits,
        }
    }

    /// Exact values (sums over all points) for the noise step `q` (quarter dB of 1/(2 n0)),
    /// divided by the weight.
    fn table(&self, q: i32) -> Arc<AxisLut> {
        let mut m = match self.tables.lock() {
            Ok(m) => m,
            Err(e) => e.into_inner(),
        };
        m.entry(q)
            .or_insert_with(|| {
                let w = 10f64.powf(f64::from(q) / 40.0);
                let build = |lev: &[f32]| -> Vec<Vec<f32>> {
                    (0..self.bits_per_axis)
                        .map(|b| {
                            let sh = self.bits_per_axis - 1 - b;
                            (0..LUT_G + 2)
                                .map(|gi| {
                                    let y = f64::from(-self.range + gi as f32 / self.scale);
                                    let e = |i: usize| -w * (y - f64::from(lev[i])).powi(2);
                                    let top = (0..lev.len()).map(e).fold(f64::MIN, f64::max);
                                    let (mut s0, mut s1) = (0f64, 0f64);
                                    for i in 0..lev.len() {
                                        let v = (e(i) - top).exp();
                                        if (i >> sh) & 1 != 0 {
                                            s1 += v
                                        } else {
                                            s0 += v
                                        }
                                    }
                                    ((s0.max(1e-300).ln() - s1.max(1e-300).ln()) / w) as f32
                                })
                                .collect()
                        })
                        .collect()
                };
                Arc::new((build(&self.levels.0), build(&self.levels.1)))
            })
            .clone()
    }

    #[inline]
    fn lut(&self, tab: &[Vec<f32>], y: f32, w: f32, out: &mut [f32; 8]) {
        let t = ((y + self.range) * self.scale).clamp(0.0, LUT_G as f32 - 0.001);
        let i = t as usize;
        let fr = t - i as f32;
        for (b, tb) in tab.iter().enumerate() {
            out[b] = w * (tb[i] + fr * (tb[i + 1] - tb[i]));
        }
    }
}

/// Noise steps of [`AxisMap::table`].
const Q_MIN: i32 = -80;
const Q_MAX: i32 = 200;

/// Tables of [`AxisMap::table`], one axis each.
type AxisLut = (Vec<Vec<f32>>, Vec<Vec<f32>>);

/// Exact soft demapping of one FEC block's cells. `n0[i]` is the noise variance per real
/// dimension of cell i. `llr` gets cells * bits_per_cell values in label-bit order
/// (positive = bit 0).
pub fn qam_demap_block(f: &PlpFec, ax: &AxisMap, cells: &[C32], n0: &[f32], llr: &mut [f32]) {
    let n = cells.len();
    let m = f.bits_per_cell();
    let nb = ax.bits_per_axis;
    let (cr, sr) = if f.rotation {
        let a = ROT_DEG[f.modulation as usize].to_radians();
        (a.cos() as f32, a.sin() as f32)
    } else {
        (1.0, 0.0)
    };
    let (mut lr, mut li) = ([0f32; 8], [0f32; 8]);
    // The tables fetched so far, by noise step. The step can change from cell to cell; asking
    // for the shared ones each time would have the decoder threads wait for each other.
    let mut have: [Option<Arc<AxisLut>>; (Q_MAX - Q_MIN + 1) as usize] = [const { None }; _];
    for s in 0..n {
        let (yi, yq, nv) = if f.rotation {
            let s1 = if s + 1 < n { s + 1 } else { 0 };
            let (ai, aq) = (cells[s].re, cells[s1].im);
            (ai * cr + aq * sr, aq * cr - ai * sr, 0.5 * (n0[s] + n0[s1]))
        } else {
            (cells[s].re, cells[s].im, n0[s])
        };
        let w = 1.0 / (2.0 * nv).max(1e-9);
        let q = (40.0 * w.log10()).round().clamp(Q_MIN as f32, Q_MAX as f32) as i32;
        let t = have[(q - Q_MIN) as usize].get_or_insert_with(|| ax.table(q));
        ax.lut(&t.0, yi, w, &mut lr);
        ax.lut(&t.1, yq, w, &mut li);
        let o = &mut llr[s * m..(s + 1) * m];
        for b in 0..nb {
            o[ax.re_bits[b]] = lr[b];
            o[ax.im_bits[b]] = li[b];
        }
    }
}

// ============================================================================ cell / time interleaver

struct CiParams {
    cell: usize,
    degree: usize,
    logic: &'static [usize],
}

fn ci_params(f: &PlpFec) -> CiParams {
    match f.modulation {
        0 => CiParams {
            cell: 8100,
            degree: 13,
            logic: &[0, 1, 4, 6],
        },
        1 => CiParams {
            cell: 4050,
            degree: 12,
            logic: &[0, 2],
        },
        2 => CiParams {
            cell: 2700,
            degree: 12,
            logic: &[0, 2],
        },
        _ => CiParams {
            cell: 2025,
            degree: 11,
            logic: &[0, 3],
        },
    }
}

fn ci_permutation(p: &CiParams) -> Vec<usize> {
    let mut perm = Vec::with_capacity(p.cell);
    let max_states = 1usize << p.degree;
    let mask = (1usize << (p.degree - 1)) - 1;
    let mut lfsr = 0usize;
    for i in 0..max_states {
        if i < 2 {
            lfsr = 0;
        } else if i == 2 {
            lfsr = 1;
        } else {
            let mut res = 0;
            for &k in p.logic {
                res ^= (lfsr >> k) & 1;
            }
            lfsr &= mask;
            lfsr >>= 1;
            lfsr |= res << (p.degree - 2);
        }
        lfsr |= (i % 2) << (p.degree - 1);
        if lfsr < p.cell {
            perm.push(lfsr);
        }
    }
    perm
}

fn ci_shifts(p: &CiParams, nb: usize) -> Vec<usize> {
    let mut sh = Vec::with_capacity(nb);
    let mut n = 0usize;
    for _ in 0..nb {
        let mut shift = p.cell;
        while shift >= p.cell {
            let mut temp = n;
            shift = 0;
            for _ in 0..p.degree {
                shift |= temp & 1;
                shift <<= 1;
                temp >>= 1;
            }
            n += 1;
        }
        sh.push(shift);
    }
    sh
}

/// The cell and time interleaver of one frame's PLP (TIME_IL_TYPE 0, one interleaving frame per
/// T2 frame), as a permutation: `out[i] = in[perm[i]]` for the forward direction.
pub struct CellInterleaver {
    /// Transmission position -> position in the FEC-block order.
    pub from: Vec<u32>,
}

impl CellInterleaver {
    pub fn new(f: &PlpFec, blocks: usize, ti_blocks: usize) -> Self {
        let p = ci_params(f);
        let perm = ci_permutation(&p);
        let (small, big, num_big, num_small) = match blocks.checked_div(ti_blocks) {
            None => (1, 1, 0, blocks),
            Some(small) => (
                small,
                blocks.div_ceil(ti_blocks),
                blocks % ti_blocks,
                ti_blocks - blocks % ti_blocks,
            ),
        };
        // ti[c] = in[...]: the cell interleaver
        let mut ti_src = vec![0u32; blocks * p.cell];
        let mut index = 0;
        let mut src = 0u32;
        for s in 0..num_small + num_big {
            let nb = if s < num_small { small } else { big };
            let sh = ci_shifts(&p, nb);
            for &shr in sh.iter().take(nb) {
                for w in 0..p.cell {
                    let mut c = perm[w] + shr;
                    if c >= p.cell {
                        c -= p.cell;
                    }
                    ti_src[c + index] = src;
                    src += 1;
                }
                index += p.cell;
            }
        }
        let from = if ti_blocks != 0 {
            let mut out = Vec::with_capacity(ti_src.len());
            let mut ti_index = 0;
            for s in 0..num_small + num_big {
                let nb = if s < num_small { small } else { big };
                let (cols, rows) = (5 * nb, p.cell / 5);
                for k in 0..rows {
                    for w in 0..cols {
                        out.push(ti_src[ti_index + rows * w + k]);
                    }
                }
                ti_index += rows * cols;
            }
            out
        } else {
            ti_src
        };
        Self { from }
    }
}

// ============================================================================ baseband framing

/// The BB scrambler sequence (1 + x^14 + x^15 from 100101010000000), `n` bits.
pub fn bb_randomiser(n: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(n);
    let mut sr: u32 = 0x4A80;
    for _ in 0..n {
        let b = (sr ^ (sr >> 1)) & 1;
        v.push(b as u8);
        sr >>= 1;
        if b != 0 {
            sr |= 0x4000;
        }
    }
    v
}

/// CRC-8 of the BB framing (x^8 + x^7 + x^6 + x^4 + x^2 + 1), a byte at a time.
pub fn crc8_table() -> [u8; 256] {
    let mut t = [0u8; 256];
    for (v, e) in t.iter_mut().enumerate() {
        let mut c = v as u32;
        for _ in 0..8 {
            c = if c & 0x80 != 0 {
                (c << 1) ^ 0xD5
            } else {
                c << 1
            };
        }
        *e = c as u8;
    }
    t
}

/// CRC-8 over bits (one per byte), MSB first, zero start.
pub fn crc8_bits(bits: &[u8]) -> u8 {
    let mut crc: u32 = 0;
    for &b in bits {
        let fb = ((crc >> 7) & 1) ^ b as u32;
        crc = (crc << 1) & 0xff;
        if fb != 0 {
            crc ^= 0xD5;
        }
    }
    crc as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `join` against the exact formula, 2 atanh(tanh(a/2) tanh(b/2)).
    #[test]
    fn join_is_close_to_exact() {
        for i in 0..=120 {
            for j in 0..=120 {
                let (a, b) = (i as f64 * 0.1, j as f64 * 0.1);
                let exact = 2.0 * ((a / 2.0).tanh() * (b / 2.0).tanh()).atanh();
                let got = f64::from(join(a as f32, b as f32));
                assert!((got - exact).abs() < 0.05, "{a} {b}: {got} for {exact}");
            }
        }
        assert_eq!(join(3.5, 1e30), 3.5); // nothing else connected
    }

    fn lcg(s: &mut u32) -> u32 {
        *s = s.wrapping_mul(1664525).wrapping_add(1013904223);
        *s >> 16
    }

    #[test]
    fn bch_corrects_twelve() {
        let bch = Bch::new();
        let k = 7032;
        let mut s = 7;
        let mut cw = vec![0u8; k + BCH_PARITY];
        for b in cw.iter_mut().take(k) {
            *b = (lcg(&mut s) & 1) as u8;
        }
        bch.encode(&mut cw, k);
        let good = cw.clone();
        assert_eq!(bch.decode(&mut cw.clone()), Some(0));
        for i in 0..12 {
            let p = (lcg(&mut s) as usize * 7 + i * 613) % cw.len();
            cw[p] ^= 1;
        }
        let n = bch.decode(&mut cw);
        assert!(n.is_some());
        assert_eq!(cw, good);
    }

    #[test]
    fn ldpc_decodes_noisy_codewords() {
        for rate in 0..8u8 {
            let f = PlpFec {
                rate,
                modulation: 0,
                rotation: false,
            };
            let code = Ldpc::new(&LDPC_SHORT[rate as usize], f.k_ldpc());
            let mut s = 11 + rate as u32;
            let mut cw = vec![0u8; N_LDPC];
            for b in cw.iter_mut().take(f.k_ldpc()) {
                *b = (lcg(&mut s) & 1) as u8;
            }
            code.encode(&mut cw);
            // BPSK at an Eb/N0 comfortably above threshold
            let sigma = if (3..6).contains(&rate) { 0.5f32 } else { 0.6 };
            let mut llr = vec![0f32; N_LDPC];
            for i in 0..N_LDPC {
                let x = if cw[i] == 0 { 1.0 } else { -1.0 };
                let u1 = (lcg(&mut s) as f32 + 1.0) / 65537.0;
                let u2 = lcg(&mut s) as f32 / 65536.0;
                let g = (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos();
                llr[i] = 2.0 * (x + sigma * g) / (sigma * sigma);
            }
            let mut w = LdpcWork::default();
            let mut hard = vec![0u8; N_LDPC];
            let (ok, _it) = code.decode(&llr, 50, &mut w, &mut hard);
            assert!(ok, "rate {rate}");
            assert_eq!(hard, cw, "rate {rate}");
        }
    }

    #[test]
    fn cell_interleaver_is_a_permutation() {
        for m in 0..4u8 {
            let f = PlpFec {
                rate: 2,
                modulation: m,
                rotation: false,
            };
            for (b, ti) in [(3usize, 0usize), (5, 2), (4, 4)] {
                let ci = CellInterleaver::new(&f, b, ti);
                let mut seen = vec![false; ci.from.len()];
                for &x in &ci.from {
                    assert!(!seen[x as usize]);
                    seen[x as usize] = true;
                }
                assert_eq!(ci.from.len(), b * f.cells_per_block());
            }
        }
    }

    #[test]
    fn demapper_inverts_mapper() {
        for m in 0..4u8 {
            for rot in [false, true] {
                let f = PlpFec {
                    rate: 0,
                    modulation: m,
                    rotation: rot,
                };
                let ax = AxisMap::new(m);
                let bpc = f.bits_per_cell();
                let labels: Vec<u16> = (0..200)
                    .map(|i| ((i * 37 + 5) % (1 << bpc)) as u16)
                    .collect();
                let mut cells = Vec::new();
                qam_map_block(&f, &labels, &mut cells);
                let n0 = vec![0.01f32; cells.len()];
                let mut llr = vec![0f32; cells.len() * bpc];
                qam_demap_block(&f, &ax, &cells, &n0, &mut llr);
                for (c, &l) in labels.iter().enumerate() {
                    for b in 0..bpc {
                        let bit = (l >> (bpc - 1 - b)) & 1;
                        assert_eq!((llr[c * bpc + b] < 0.0) as u16, bit, "m {m} rot {rot}");
                    }
                }
            }
        }
    }
}
