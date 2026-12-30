// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto (tezuka_fw DVB-T2)
// Rust port for datvrepeater (C) 2026 cpicoto.

//! The 2K SISO one-PLP T2 frame (EN 302 755 clauses 7 to 9): L1-pre and L1-post signalling,
//! the frame of cells, the frequency interleaver, pilots and the P1 symbol. A port of tezuka_fw's
//! `app/dvbt/src/dvbt2_frame.h`, which was checked cell for cell against GNU Radio gr-dtv.

use crate::fec::{Bch, Ldpc, BCH_PARITY, N_LDPC};
use crate::tables::*;
use rustfft::num_complex::Complex32 as C32;

pub const FFT: usize = 2048;
pub const K_TOTAL: usize = 1705;
pub const N_P2: usize = 8;
pub const C_P2: usize = 1118;
pub const L1PRE_CELLS: usize = 1840;
pub const L1POST_MAX: usize = 1504;
pub const L1POST_INFO: usize = 318;
pub const P1_LEN: usize = 2048;
pub const PN_CHIPS: usize = 2624;
/// S1 of a T2-Lite SISO signal (T2-Base SISO is 0).
pub const S1_LITE: u8 = 3;

/// Carrier types of the maps.
pub const CAR_DATA: u8 = 0;
pub const CAR_P2: u8 = 1;
pub const CAR_EMPTY: u8 = 2;
pub const CAR_SCATTERED: u8 = 3;
pub const CAR_CONTINUAL: u8 = 4;

/// The configuration of a signal, as L1 signals it.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Cfg {
    /// PLP_MOD: 0 QPSK, 1 16-QAM, 2 64-QAM, 3 256-QAM.
    pub plp_mod: u8,
    /// PLP_COD: 0 1/2, 1 3/5, 2 2/3, 3 3/4, 4 4/5, 5 5/6; T2-Lite only: 6 1/3, 7 2/5.
    pub plp_cod: u8,
    pub plp_rotation: bool,
    /// 16200-bit FEC blocks per T2 frame.
    pub fec_blocks: usize,
    /// TIME_IL_LENGTH: time interleaver blocks per frame, 0 = off.
    pub ti_blocks: usize,
    /// 0 1/32, 1 1/16, 2 1/8, 3 1/4.
    pub gi: u8,
    /// Pilot pattern 1..7 (2K has 1, 2, 3, 4, 5 and 7).
    pub pp: u8,
    /// L1-post constellation: 0 BPSK, 1 QPSK, 2 16-QAM, 3 64-QAM.
    pub l1_mod: u8,
    /// Data symbols per frame (L_data), the P2 symbols excluded.
    pub data_symbols: usize,
    /// T2 frames per superframe.
    pub num_t2_frames: usize,
    /// 0 = 1.1.1, 1 = 1.2.1, 2 = 1.3.1.
    pub t2_version: u8,
    pub l1_scrambled: bool,
    pub hem: bool,
    pub cell_id: u16,
    pub network_id: u16,
    pub t2_system_id: u16,
    pub frequency: u32,
    pub plp_id: u8,
    pub plp_group_id: u8,
    pub lite: bool,
}

impl Cfg {
    /// Guard interval samples of a 2K symbol.
    pub fn guard_samples(&self) -> usize {
        FFT >> (5 - self.gi as usize)
    }
    pub fn describe(&self) -> String {
        format!(
            "DVB-T2{} 2K {} {} GI 1/{} PP{} {} blocks/frame{}{}",
            if self.lite { "-Lite" } else { "" },
            crate::fec::mod_name(self.plp_mod),
            crate::fec::rate_name(self.plp_cod),
            32 >> self.gi,
            self.pp,
            self.fec_blocks,
            if self.plp_rotation { ", rotated" } else { "" },
            if self.ti_blocks > 0 {
                format!(", TI {}", self.ti_blocks)
            } else {
                String::new()
            }
        )
    }
}

/// Why a configuration cannot be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameError {
    Unsupported,
    DoesNotFit,
    Internal,
}

/// Sizes, maps and tables of one configuration.
pub struct Frame {
    pub cfg: Cfg,
    pub c_data: usize,
    pub n_fc: usize,
    pub c_fc: usize,
    pub dx: usize,
    pub dy: usize,
    pub symbols: usize,
    pub cells_per_block: usize,
    pub plp_cells: usize,
    pub n_post: usize,
    pub n_punc: usize,
    pub l1post_cells: usize,
    pub dummy_cells: usize,
    pub frame_cells: usize,
    pub sp_amp: f32,
    pub cp_amp: f32,
    pub p2_amp: f32,
    pub h_p2: [Vec<u16>; 2],
    pub h_data: [Vec<u16>; 2],
    pub h_fc: [Vec<u16>; 2],
    pub map_p2: Vec<u8>,
    pub map_fc: Vec<u8>,
    pub map_data: Vec<Vec<u8>>,
    pub prbs: Vec<u8>,
    pub pn: Vec<u8>,
}

// ---------------------------------------------------------------------------- bit helpers

fn put(bits: &mut [u8], pos: usize, value: u32, n: usize) -> usize {
    for i in 0..n {
        bits[pos + i] = ((value >> (n - 1 - i)) & 1) as u8;
    }
    pos + n
}

/// CRC-32 (0x04C11DB7, start 0xFFFFFFFF, not inverted) over `n` bits, appended MSB first.
pub fn crc32_append(bits: &mut [u8], n: usize) -> usize {
    let crc = crc32_bits(&bits[..n]);
    put(bits, n, crc, 32)
}

pub fn crc32_bits(bits: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &b in bits {
        let fb = b as u32 ^ (crc >> 31);
        crc <<= 1;
        if fb != 0 {
            crc ^= 0x04C1_1DB7;
        }
    }
    crc
}

/// The 15-bit PRBS of the BB scrambler: scrambles the L1-post and gives the dummy cells.
pub fn prbs15(sr: &mut u32) -> u8 {
    let b = (*sr ^ (*sr >> 1)) & 1;
    *sr >>= 1;
    if b != 0 {
        *sr |= 0x4000;
    }
    b as u8
}

/// Marks `n_punc` parity bits as punctured (value 2): whole groups in `order`, then part of the next.
pub fn puncture(parity: &mut [u8], order: &[usize], n_punc: usize, q: usize) {
    let full = n_punc / 360;
    for &o in order.iter().take(full) {
        for i in 0..360 {
            parity[i * q + o] = 2;
        }
    }
    for i in 0..n_punc - full * 360 {
        parity[i * q + order[full]] = 2;
    }
}

/// L1 constellations (clause 7.3.3.2): `v` holds the cell's bits, first bit in the MSB.
pub fn l1_point(l1_mod: u8, v: u32) -> C32 {
    const L16: [f64; 4] = [3.0, 1.0, -3.0, -1.0];
    const L64: [f64; 8] = [7.0, 5.0, 1.0, 3.0, -7.0, -5.0, -1.0, -3.0];
    let v = v as usize;
    match l1_mod {
        0 => C32::new(if v != 0 { -1.0 } else { 1.0 }, 0.0),
        1 => {
            let n = 2f64.sqrt();
            C32::new(
                ((if v & 2 != 0 { -1.0 } else { 1.0 }) / n) as f32,
                ((if v & 1 != 0 { -1.0 } else { 1.0 }) / n) as f32,
            )
        }
        2 => {
            let n = 10f64.sqrt();
            C32::new(
                (L16[((v & 8) >> 2) | ((v & 2) >> 1)] / n) as f32,
                (L16[((v & 4) >> 1) | (v & 1)] / n) as f32,
            )
        }
        _ => {
            let n = 42f64.sqrt();
            C32::new(
                (L64[((v & 0x20) >> 3) | ((v & 8) >> 2) | ((v & 2) >> 1)] / n) as f32,
                (L64[((v & 0x10) >> 2) | ((v & 4) >> 1) | (v & 1)] / n) as f32,
            )
        }
    }
}

/// The bit demultiplexer of 16-QAM and 64-QAM L1-post cells.
pub const L1_MUX16: [usize; 8] = [7, 1, 3, 5, 2, 4, 6, 0];
pub const L1_MUX64: [usize; 12] = [11, 8, 5, 2, 10, 7, 4, 1, 9, 6, 3, 0];

/// Sizes of the L1-post of one PLP coded with `l1_mod` (clause 7.3.1.2): (n_post, n_punc, cells).
pub fn l1post_sizes(l1_mod: u8) -> (usize, usize, usize) {
    let eta = if l1_mod == 0 { 1 } else { 2 * l1_mod as usize };
    let n_punc_temp: usize = (6 * (7032 - 350)) / 5;
    let n_post_temp = 350 + 168 + 9000 - n_punc_temp;
    let n_post = n_post_temp.div_ceil(eta * N_P2) * eta * N_P2;
    let n_punc = n_punc_temp - (n_post - n_post_temp);
    (n_post, n_punc, n_post / eta)
}

/// The three codes of the L1 signalling.
pub struct L1Codes {
    pub bch: Bch,
    pub pre: Ldpc,
    pub post: Ldpc,
}

impl Default for L1Codes {
    fn default() -> Self {
        Self::new()
    }
}

impl L1Codes {
    pub fn new() -> Self {
        Self {
            bch: Bch::new(),
            pre: Ldpc::new(&LDPC_L1PRE, 3240),
            post: Ldpc::new(&LDPC_SHORT[0], 7200),
        }
    }
}

impl Frame {
    pub fn new(cfg: &Cfg) -> Result<Self, FrameError> {
        const C_DATA: [usize; 7] = [1522, 1532, 1596, 1602, 1632, 0, 1646];
        const N_FC: [usize; 7] = [1136, 1420, 1420, 1562, 1562, 0, 1632];
        const C_FC: [usize; 7] = [804, 1309, 980, 1415, 1088, 0, 1396];
        const DXS: [usize; 7] = [3, 6, 6, 12, 12, 24, 24];
        const DYS: [usize; 7] = [4, 2, 4, 2, 4, 2, 4];
        const SP: [f32; 7] = [
            4.0 / 3.0,
            4.0 / 3.0,
            7.0 / 4.0,
            7.0 / 4.0,
            7.0 / 3.0,
            7.0 / 3.0,
            7.0 / 3.0,
        ];
        const PERM: [[usize; 10]; 2] = [
            [4, 3, 9, 6, 2, 8, 1, 5, 7, 0],
            [6, 9, 4, 8, 5, 1, 0, 7, 2, 3],
        ];
        let c = cfg;
        if c.pp < 1 || c.pp > 7 || c.pp == 6 || c.gi > 3 || c.plp_mod > 3 || c.plp_cod > 7 {
            return Err(FrameError::Unsupported);
        }
        let bad_rate = if c.lite {
            c.plp_cod == 4 || c.plp_cod == 5 || c.t2_version < 2
        } else {
            c.plp_cod > 5
        };
        if bad_rate || c.l1_mod > 3 || c.t2_version > 2 {
            return Err(FrameError::Unsupported);
        }
        if c.num_t2_frames < 1
            || c.num_t2_frames > 255
            || c.data_symbols < 1
            || N_P2 + c.data_symbols > PN_CHIPS
        {
            return Err(FrameError::Unsupported);
        }
        if c.fec_blocks < 1 || c.fec_blocks > 1023 || c.ti_blocks > 255 {
            return Err(FrameError::Unsupported);
        }
        let p = c.pp as usize - 1;
        let mut n_fc = N_FC[p];
        let mut c_fc = C_FC[p];
        if (c.gi == 0 && c.pp == 4) || (c.gi == 1 && c.pp == 2) {
            n_fc = 0;
            c_fc = 0;
        }
        let (dx, dy) = (DXS[p], DYS[p]);
        let c_data = C_DATA[p];
        let symbols = N_P2 + c.data_symbols;
        let (n_post, n_punc, l1post_cells) = l1post_sizes(c.l1_mod);
        let cells_per_block = N_LDPC / (2 * (c.plp_mod as usize + 1));
        let plp_cells = c.fec_blocks * cells_per_block;
        let frame_cells = if n_fc > 0 {
            N_P2 * C_P2 + (c.data_symbols - 1) * c_data + n_fc
        } else {
            N_P2 * C_P2 + c.data_symbols * c_data
        };
        let room = frame_cells as i64
            - L1PRE_CELLS as i64
            - l1post_cells as i64
            - (n_fc as i64 - c_fc as i64);
        if (plp_cells as i64) > room {
            return Err(FrameError::DoesNotFit);
        }
        let dummy_cells = (room - plp_cells as i64) as usize;

        let mut prbs = vec![0u8; K_TOTAL];
        let mut sr: u32 = 0x7ff;
        for v in prbs.iter_mut() {
            let b = (sr ^ (sr >> 2)) & 1;
            *v = (sr & 1) as u8;
            sr >>= 1;
            if b != 0 {
                sr |= 0x400;
            }
        }
        let pn: Vec<u8> = (0..PN_CHIPS)
            .map(|i| (PN_TABLE[i >> 3] >> (7 - (i & 7))) & 1)
            .collect();

        let mut map_p2: Vec<u8> = (0..K_TOTAL)
            .map(|i| if i % 3 == 0 { CAR_P2 } else { CAR_DATA })
            .collect();
        for &r in P2_RESERVED_2K.iter() {
            map_p2[r] = CAR_EMPTY;
        }
        let mut map_data = vec![vec![CAR_DATA; K_TOTAL]; dy];
        for (s, m) in map_data.iter_mut().enumerate() {
            for &cp in CP_2K[p] {
                m[cp % 1632] = CAR_CONTINUAL;
            }
            for (i, v) in m.iter_mut().enumerate() {
                if i % (dx * dy) == dx * s {
                    *v = CAR_SCATTERED;
                }
            }
            m[0] = CAR_SCATTERED;
            m[K_TOTAL - 1] = CAR_SCATTERED;
        }
        let mut map_fc = vec![CAR_DATA; K_TOTAL];
        for i in (0..K_TOTAL).step_by(dx) {
            map_fc[i] = CAR_SCATTERED;
        }
        if c.pp == 7 {
            map_fc[K_TOTAL - 2] = CAR_SCATTERED;
        }
        map_fc[0] = CAR_SCATTERED;
        map_fc[K_TOTAL - 1] = CAR_SCATTERED;
        let count = |m: &[u8]| m.iter().filter(|&&x| x == CAR_DATA).count();
        if count(&map_p2) != C_P2
            || map_data.iter().any(|m| count(m) != c_data)
            || (n_fc > 0 && count(&map_fc) != n_fc)
        {
            return Err(FrameError::Internal);
        }

        let mut h_p2 = [Vec::with_capacity(C_P2), Vec::with_capacity(C_P2)];
        let mut h_data = [Vec::with_capacity(c_data), Vec::with_capacity(c_data)];
        let mut h_fc = [Vec::with_capacity(n_fc), Vec::with_capacity(n_fc)];
        let mut lfsr = 0usize;
        for i in 0..2048usize {
            if i < 2 {
                lfsr = 0;
            } else if i == 2 {
                lfsr = 1;
            } else {
                lfsr = (lfsr >> 1) | (((lfsr ^ (lfsr >> 3)) & 1) << 9);
            }
            for par in 0..2 {
                let mut h = (i & 1) * 1024;
                for n in 0..10 {
                    h |= ((lfsr >> n) & 1) << PERM[par][n];
                }
                if h < C_P2 {
                    h_p2[par].push(h as u16);
                }
                if h < c_data {
                    h_data[par].push(h as u16);
                }
                if h < n_fc {
                    h_fc[par].push(h as u16);
                }
            }
        }
        for par in 0..2 {
            if h_p2[par].len() != C_P2 || h_data[par].len() != c_data || h_fc[par].len() != n_fc {
                return Err(FrameError::Internal);
            }
        }
        Ok(Self {
            cfg: cfg.clone(),
            c_data,
            n_fc,
            c_fc,
            dx,
            dy,
            symbols,
            cells_per_block,
            plp_cells,
            n_post,
            n_punc,
            l1post_cells,
            dummy_cells,
            frame_cells,
            sp_amp: SP[p],
            cp_amp: 4.0 / 3.0,
            p2_amp: (31f32).sqrt() / 5.0,
            h_p2,
            h_data,
            h_fc,
            map_p2,
            map_fc,
            map_data,
            prbs,
            pn,
        })
    }

    /// The largest number of FEC blocks that fit in a frame of this configuration.
    pub fn max_fec_blocks(cfg: &Cfg) -> usize {
        let mut c = cfg.clone();
        c.fec_blocks = 1;
        match Frame::new(&c) {
            Ok(f) => ((f.plp_cells + f.dummy_cells) / f.cells_per_block).min(1023),
            Err(_) => 0,
        }
    }

    /// Carrier map of symbol `sym` (0 = first P2).
    pub fn map(&self, sym: usize) -> &[u8] {
        if sym < N_P2 {
            &self.map_p2
        } else if self.n_fc > 0 && sym == self.symbols - 1 {
            &self.map_fc
        } else {
            &self.map_data[sym % self.dy]
        }
    }

    /// Cells of symbol `sym`.
    pub fn symbol_size(&self, sym: usize) -> usize {
        if sym < N_P2 {
            C_P2
        } else if self.n_fc > 0 && sym == self.symbols - 1 {
            self.n_fc
        } else {
            self.c_data
        }
    }

    fn interleaver(&self, sym: usize) -> &[u16] {
        if sym < N_P2 {
            &self.h_p2[sym & 1]
        } else if self.n_fc > 0 && sym == self.symbols - 1 {
            &self.h_fc[sym & 1]
        } else {
            &self.h_data[sym & 1]
        }
    }

    /// Reference value (before boosting) of a pilot at carrier `k` of symbol `sym`: +1 or -1.
    pub fn pilot_sign(&self, sym: usize, k: usize) -> f32 {
        if (self.prbs[k] ^ self.pn[sym]) != 0 {
            -1.0
        } else {
            1.0
        }
    }

    /// Boosted amplitude of a carrier type.
    pub fn pilot_amp(&self, t: u8) -> f32 {
        match t {
            CAR_P2 => self.p2_amp,
            CAR_SCATTERED => self.sp_amp,
            CAR_CONTINUAL => self.cp_amp,
            _ => 0.0,
        }
    }

    /// L1-pre cells (1840 BPSK).
    pub fn l1pre_encode(&self, codes: &L1Codes) -> Vec<C32> {
        let c = &self.cfg;
        let mut cw = vec![0u8; N_LDPC];
        let mut n = 0;
        n = put(&mut cw, n, 0, 8);
        n = put(&mut cw, n, 0, 1);
        n = put(&mut cw, n, if c.lite { S1_LITE as u32 } else { 0 }, 3);
        n = put(&mut cw, n, 0, 4);
        n = put(&mut cw, n, 0, 1);
        n = put(&mut cw, n, c.gi as u32, 3);
        n = put(&mut cw, n, 0, 4);
        n = put(&mut cw, n, c.l1_mod as u32, 4);
        n = put(&mut cw, n, 0, 2);
        n = put(&mut cw, n, 0, 2);
        n = put(&mut cw, n, self.l1post_cells as u32, 18);
        n = put(&mut cw, n, L1POST_INFO as u32, 18);
        n = put(&mut cw, n, c.pp as u32 - 1, 4);
        n = put(&mut cw, n, 0, 8);
        n = put(&mut cw, n, c.cell_id as u32, 16);
        n = put(&mut cw, n, c.network_id as u32, 16);
        n = put(&mut cw, n, c.t2_system_id as u32, 16);
        n = put(&mut cw, n, c.num_t2_frames as u32, 8);
        n = put(&mut cw, n, c.data_symbols as u32, 12);
        n = put(&mut cw, n, 0, 3);
        n = put(&mut cw, n, 0, 1);
        n = put(&mut cw, n, 1, 3);
        n = put(&mut cw, n, 0, 3);
        n = put(&mut cw, n, c.t2_version as u32, 4);
        n = put(&mut cw, n, (c.t2_version >= 2 && c.l1_scrambled) as u32, 1);
        n = put(&mut cw, n, 0, 1);
        n = put(&mut cw, n, 0, 4);
        let n = crc32_append(&mut cw, n);
        codes.bch.encode(&mut cw, 3072);
        codes.pre.encode(&mut cw);
        puncture(&mut cw[3240..], &PUNC_PRE, 31 * 360 + 328, 36);
        let mut out = Vec::with_capacity(L1PRE_CELLS);
        out.extend(cw[..n].iter().map(|&b| l1_point(0, b as u32)));
        out.extend(
            cw[3072..3072 + BCH_PARITY]
                .iter()
                .map(|&b| l1_point(0, b as u32)),
        );
        out.extend(
            cw[3240..]
                .iter()
                .filter(|&&b| b != 2)
                .map(|&b| l1_point(0, b as u32)),
        );
        debug_assert_eq!(out.len(), L1PRE_CELLS);
        out
    }

    /// L1-post cells of T2 frame `frame_idx`.
    pub fn l1post_encode(&self, codes: &L1Codes, frame_idx: usize) -> Vec<C32> {
        let c = &self.cfg;
        let mut cw = vec![0u8; N_LDPC];
        let bits = if c.l1_mod == 0 {
            1
        } else {
            2 * c.l1_mod as usize
        };
        let order: &[usize] = match c.l1_mod {
            2 => &PUNC_POST_16,
            3 => &PUNC_POST_64,
            _ => &PUNC_POST_QPSK,
        };
        let mut n = 0;
        n = put(&mut cw, n, 1, 15);
        n = put(&mut cw, n, 1, 8);
        n = put(&mut cw, n, 0, 4);
        n = put(&mut cw, n, 0, 8);
        n = put(&mut cw, n, 0, 3);
        n = put(&mut cw, n, c.frequency, 32);
        n = put(&mut cw, n, c.plp_id as u32, 8);
        n = put(&mut cw, n, 1, 3);
        n = put(&mut cw, n, 3, 5);
        n = put(&mut cw, n, 0, 1);
        n = put(&mut cw, n, 0, 3);
        n = put(&mut cw, n, 0, 8);
        n = put(&mut cw, n, c.plp_group_id as u32, 8);
        n = put(&mut cw, n, c.plp_cod as u32, 3);
        n = put(&mut cw, n, c.plp_mod as u32, 3);
        n = put(&mut cw, n, c.plp_rotation as u32, 1);
        n = put(&mut cw, n, 0, 2);
        n = put(&mut cw, n, c.fec_blocks as u32, 10);
        n = put(&mut cw, n, 1, 8);
        n = put(&mut cw, n, c.ti_blocks as u32, 8);
        n = put(&mut cw, n, 0, 1);
        n = put(&mut cw, n, 0, 1);
        n = put(&mut cw, n, 0, 1);
        n = put(&mut cw, n, 0, 11);
        n = put(
            &mut cw,
            n,
            if c.t2_version == 0 {
                0
            } else if c.hem {
                2
            } else {
                1
            },
            2,
        );
        n = put(&mut cw, n, 0, 1);
        n = put(&mut cw, n, 0, 1);
        n = put(&mut cw, n, 0, 2);
        n = put(&mut cw, n, 0, 30);
        n = put(&mut cw, n, (frame_idx % c.num_t2_frames) as u32, 8);
        n = put(&mut cw, n, 0, 22);
        n = put(&mut cw, n, 0, 22);
        n = put(&mut cw, n, 0, 8);
        n = put(&mut cw, n, 0, 3);
        n = put(&mut cw, n, 0, 8);
        n = put(&mut cw, n, c.plp_id as u32, 8);
        n = put(&mut cw, n, 0, 22);
        n = put(&mut cw, n, c.fec_blocks as u32, 10);
        n = put(&mut cw, n, 0, 8);
        n = put(&mut cw, n, 0, 8);
        let n = crc32_append(&mut cw, n);
        if c.t2_version >= 2 && c.l1_scrambled {
            let mut sr = 0x4A80;
            for b in cw.iter_mut().take(n) {
                *b ^= prbs15(&mut sr);
            }
        }
        codes.bch.encode(&mut cw, 7032);
        codes.post.encode(&mut cw);
        puncture(&mut cw[7200..], order, self.n_punc, 25);
        let mut b = Vec::with_capacity(self.n_post);
        b.extend_from_slice(&cw[..n]);
        b.extend_from_slice(&cw[7032..7200]);
        b.extend(cw[7200..].iter().copied().filter(|&x| x != 2));
        debug_assert_eq!(b.len(), self.n_post);
        let mut out = Vec::with_capacity(self.l1post_cells);
        if c.l1_mod >= 2 {
            let mux: &[usize] = if c.l1_mod == 2 { &L1_MUX16 } else { &L1_MUX64 };
            let cols = 2 * bits;
            let rows = self.n_post / cols;
            for k in 0..rows {
                let mut v = 0u32;
                for &e in mux.iter().take(cols) {
                    v = (v << 1) | b[rows * e + k] as u32;
                }
                out.push(l1_point(c.l1_mod, v >> bits));
                out.push(l1_point(c.l1_mod, v & ((1 << bits) - 1)));
            }
        } else {
            for chunk in b.chunks(bits) {
                let v = chunk.iter().fold(0u32, |v, &x| (v << 1) | x as u32);
                out.push(l1_point(c.l1_mod, v));
            }
        }
        out
    }

    /// One T2 frame of cells (`frame_cells`) from the PLP cells of that frame, before the
    /// frequency interleaver.
    pub fn frame_map(&self, l1pre: &[C32], l1post: &[C32], plp: &[C32]) -> Vec<C32> {
        let mut out = vec![C32::new(0.0, 0.0); self.frame_cells];
        let pre_sym = L1PRE_CELLS / N_P2;
        let post_sym = self.l1post_cells / N_P2;
        let rest = C_P2 - pre_sym - post_sym;
        for n in 0..N_P2 {
            let s = &mut out[n * C_P2..];
            for j in 0..pre_sym {
                s[j] = l1pre[n + j * N_P2];
            }
            for j in 0..post_sym {
                s[pre_sym + j] = l1post[n + j * N_P2];
            }
        }
        let mut sr = 0x4A80u32;
        let mut o = pre_sym + post_sym;
        let (mut sym, mut left) = (0usize, rest);
        for pos in 0..self.frame_cells - L1PRE_CELLS - self.l1post_cells {
            let v = if pos < self.plp_cells {
                plp[pos]
            } else if pos < self.plp_cells + self.dummy_cells {
                C32::new(if prbs15(&mut sr) != 0 { -1.0 } else { 1.0 }, 0.0)
            } else {
                C32::new(0.0, 0.0)
            };
            out[o] = v;
            o += 1;
            if sym < N_P2 {
                left -= 1;
                if left == 0 {
                    sym += 1;
                    left = rest;
                    if sym < N_P2 {
                        o += pre_sym + post_sym;
                    }
                }
            }
        }
        out
    }

    /// Frequency interleaver of one symbol: `out[i] = in[h[i]]`.
    pub fn freq_interleave_sym(&self, sym: usize, input: &[C32], out: &mut [C32]) {
        for (o, &h) in out.iter_mut().zip(self.interleaver(sym)) {
            *o = input[h as usize];
        }
    }

    /// Inverse of [`Self::freq_interleave_sym`], generic over the element type.
    pub fn freq_deinterleave_sym<T: Copy>(&self, sym: usize, input: &[T], out: &mut [T]) {
        for (i, &h) in self.interleaver(sym).iter().enumerate() {
            out[h as usize] = input[i];
        }
    }

    /// Carriers 0..1704 of symbol `sym` from its interleaved cells; returns the cells used.
    pub fn symbol_carriers(&self, sym: usize, cells: &[C32], car: &mut [C32]) -> usize {
        let map = self.map(sym);
        let mut used = 0;
        for k in 0..K_TOTAL {
            if map[k] == CAR_DATA {
                car[k] = cells[used];
                used += 1;
            } else {
                car[k] = C32::new(self.pilot_amp(map[k]) * self.pilot_sign(sym, k), 0.0);
            }
        }
        used
    }

    /// The PLP cells (and a per-cell value carried along, such as the noise) out of one
    /// de-interleaved frame.
    pub fn frame_demap<T: Copy>(&self, frame: &[T], plp: &mut [T]) {
        let l1_sym = (L1PRE_CELLS + self.l1post_cells) / N_P2;
        let rest = C_P2 - l1_sym;
        let mut got = 0;
        for n in 0..N_P2 {
            if got >= self.plp_cells {
                break;
            }
            let take = (self.plp_cells - got).min(rest);
            plp[got..got + take]
                .copy_from_slice(&frame[n * C_P2 + l1_sym..n * C_P2 + l1_sym + take]);
            got += take;
        }
        if got < self.plp_cells {
            let k = self.plp_cells - got;
            plp[got..].copy_from_slice(&frame[N_P2 * C_P2..N_P2 * C_P2 + k]);
        }
    }
}

/// L1 cells out of the 8 de-interleaved P2 symbols: L1-pre, then `l1post_cells` L1-post cells.
pub fn l1_demap<T: Copy + Default>(p2: &[T], l1post_cells: usize) -> (Vec<T>, Vec<T>) {
    let pre_sym = L1PRE_CELLS / N_P2;
    let post_sym = l1post_cells / N_P2;
    let mut pre = vec![T::default(); L1PRE_CELLS];
    let mut post = vec![T::default(); l1post_cells];
    for n in 0..N_P2 {
        let s = &p2[n * C_P2..];
        for j in 0..pre_sym {
            pre[n + j * N_P2] = s[j];
        }
        for j in 0..post_sym {
            post[n + j * N_P2] = s[pre_sym + j];
        }
    }
    (pre, post)
}

/// The P1 symbol (clause 9.8), 2048 samples at the elementary period, unit mean power:
/// 384 DBPSK carriers of a 1K symbol, parts C, A, B.
pub fn p1_build(s1: u8, s2: u8) -> Vec<C32> {
    let mut m = Vec::with_capacity(384);
    for i in 0..8 {
        for j in (0..8).rev() {
            m.push((P1_S1[s1 as usize * 8 + i] >> j) & 1);
        }
    }
    for i in 0..32 {
        for j in (0..8).rev() {
            m.push((P1_S2[s2 as usize * 32 + i] >> j) & 1);
        }
    }
    for i in 0..8 {
        for j in (0..8).rev() {
            m.push((P1_S1[s1 as usize * 8 + i] >> j) & 1);
        }
    }
    let mut x = [0f64; 384];
    let mut v = 1.0f64;
    let mut sr = 0x4e46u32;
    for i in 0..384 {
        if m[i] != 0 {
            v = -v;
        }
        x[i] = if prbs15(&mut sr) != 0 { -v } else { v };
    }
    let pi2 = std::f64::consts::TAU;
    let mut p1 = vec![C32::new(0.0, 0.0); P1_LEN];
    let sc = 1.0 / 384f64.sqrt();
    for t in 0..1024usize {
        let (mut ar, mut ai, mut br, mut bi) = (0f64, 0f64, 0f64, 0f64);
        for i in 0..384 {
            let bin = P1_CARRIERS[i] as i64 + 86 - 512;
            let pa = pi2 * ((bin * t as i64).rem_euclid(1024)) as f64 / 1024.0;
            let pb = pi2 * (((bin + 1) * t as i64).rem_euclid(1024)) as f64 / 1024.0;
            ar += x[i] * pa.cos();
            ai += x[i] * pa.sin();
            br += x[i] * pb.cos();
            bi += x[i] * pb.sin();
        }
        p1[542 + t] = C32::new((ar * sc) as f32, (ai * sc) as f32);
        if t < 542 {
            p1[t] = C32::new((br * sc) as f32, (bi * sc) as f32);
        } else {
            p1[1024 + t] = C32::new((br * sc) as f32, (bi * sc) as f32);
        }
    }
    p1
}

/// The DBPSK-decoded S1/S2 bit patterns of the 384 P1 carriers, for every (S1, S2).
pub fn p1_patterns() -> Vec<(u8, u8, [u8; 384])> {
    let mut out = Vec::new();
    for s1 in 0..8u8 {
        for s2 in 0..16u8 {
            let mut m = [0u8; 384];
            let mut n = 0;
            for i in 0..8 {
                for j in (0..8).rev() {
                    m[n] = (P1_S1[s1 as usize * 8 + i] >> j) & 1;
                    n += 1;
                }
            }
            for i in 0..32 {
                for j in (0..8).rev() {
                    m[n] = (P1_S2[s2 as usize * 32 + i] >> j) & 1;
                    n += 1;
                }
            }
            for i in 0..8 {
                for j in (0..8).rev() {
                    m[n] = (P1_S1[s1 as usize * 8 + i] >> j) & 1;
                    n += 1;
                }
            }
            out.push((s1, s2, m));
        }
    }
    out
}

/// The P1 scrambling sequence of the 384 carriers (+1 / -1).
pub fn p1_scrambling() -> [f32; 384] {
    let mut sr = 0x4e46u32;
    let mut out = [0f32; 384];
    for o in out.iter_mut() {
        *o = if prbs15(&mut sr) != 0 { -1.0 } else { 1.0 };
    }
    out
}
