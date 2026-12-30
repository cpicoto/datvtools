// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto (tezuka_fw DVB-T2)
// Rust port for datvrepeater (C) 2026 cpicoto.

//! L1-pre and L1-post decoding from the 8 P2 symbols, with no prior knowledge but 2K SISO
//! (`dvbt2_rx_l1` of tezuka_fw's `dvbt2_rx.cpp`).

use rustfft::num_complex::Complex32 as C32;

use crate::fec::LdpcWork;
use crate::frame::*;
use crate::tables::*;

/// What L1 says beyond the configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct L1Info {
    pub frame_idx: usize,
    pub num_plp: usize,
    pub plp_num_blocks: usize,
    pub s1: u8,
    pub s2: u8,
    pub pre_iterations: usize,
    pub post_iterations: usize,
}

/// Why L1 did not give a configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum L1Error {
    /// L1-pre did not pass its CRC.
    Pre,
    /// L1-post did not pass its CRC.
    Post,
    /// Valid signalling of a mode this receiver does not handle.
    Unsupported(String),
}

const KNOWN: f32 = 30.0;
const CLAMP: f32 = 20.0;
const ITER: [usize; 2] = [8, 50];

fn clamp(v: f32) -> f32 {
    v.clamp(-CLAMP, CLAMP)
}

fn get(b: &[u8], pos: &mut usize, n: usize) -> u32 {
    let mut v = 0u32;
    for _ in 0..n {
        v = (v << 1) | b[*pos] as u32;
        *pos += 1;
    }
    v
}

fn crc_ok(cw: &[u8], n: usize) -> bool {
    let crc = crc32_bits(&cw[..n]);
    (0..32).all(|i| cw[n + i] == ((crc >> (31 - i)) & 1) as u8)
}

fn l1_cell_llr(l1_mod: u8, bits: usize, y: C32, n0: f32, out: &mut [f32]) {
    let mut d0 = [f32::MAX; 6];
    let mut d1 = [f32::MAX; 6];
    for v in 0..(1u32 << bits) {
        let p = l1_point(l1_mod, v);
        let d = (y - p).norm_sqr();
        for e in 0..bits {
            let m = if (v >> (bits - 1 - e)) & 1 != 0 {
                &mut d1[e]
            } else {
                &mut d0[e]
            };
            if d < *m {
                *m = d;
            }
        }
    }
    for e in 0..bits {
        out[e] = clamp((d1[e] - d0[e]) / (2.0 * n0));
    }
}

/// The L1 decoder: its codes and buffers.
pub struct L1Decoder {
    codes: L1Codes,
    probe: Frame,
    work: LdpcWork,
}

impl Default for L1Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl L1Decoder {
    pub fn new() -> Self {
        // any valid configuration: the P2 symbols look the same in all of them
        let c = Cfg {
            pp: 4,
            num_t2_frames: 2,
            data_symbols: 16,
            fec_blocks: 1,
            ..Default::default()
        };
        Self {
            codes: L1Codes::new(),
            probe: Frame::new(&c).expect("probe configuration"),
            work: LdpcWork::default(),
        }
    }

    /// Decodes L1 from the data cells of the 8 P2 symbols (8 x 1118, equalised to unit mean power,
    /// in carrier order, still frequency interleaved) and their noise variance per real dimension.
    pub fn decode(&mut self, p2: &[C32], n0: &[f32]) -> Result<(Cfg, L1Info), L1Error> {
        let mut de = vec![C32::new(0.0, 0.0); N_P2 * C_P2];
        let mut den = vec![0f32; N_P2 * C_P2];
        for l in 0..N_P2 {
            let r = l * C_P2..(l + 1) * C_P2;
            self.probe
                .freq_deinterleave_sym(l, &p2[r.clone()], &mut de[r.clone()]);
            self.probe
                .freq_deinterleave_sym(l, &n0[r.clone()], &mut den[r]);
        }
        for v in den.iter_mut() {
            *v = v.max(0.02);
        }
        let (pre, pre_n0) = (l1_demap(&de, 0).0, l1_demap(&den, 0).0);
        let mut info = L1Info::default();
        let mut cfg = Cfg::default();

        // ---- L1-pre: 200 bits, 2872 zeros, 168 BCH bits, then the parity bits not punctured
        let mut llr = vec![0f32; 16200];
        let mut c = 0;
        let bpsk = |c: usize| clamp(2.0 * pre[c].re / pre_n0[c]);
        for v in llr.iter_mut().take(200) {
            *v = bpsk(c);
            c += 1;
        }
        for v in llr.iter_mut().take(3072).skip(200) {
            *v = KNOWN;
        }
        for v in llr.iter_mut().take(3240).skip(3072) {
            *v = bpsk(c);
            c += 1;
        }
        let mut mark = vec![0u8; 12960];
        puncture(&mut mark, &PUNC_PRE, 31 * 360 + 328, 36);
        for i in 0..12960 {
            llr[3240 + i] = if mark[i] == 2 {
                0.0
            } else {
                c += 1;
                bpsk(c - 1)
            };
        }
        let mut hard = vec![0u8; 16200];
        let mut good = false;
        let mut cw = Vec::new();
        for &it in &ITER {
            let (_, n) = self.codes.pre.decode(&llr, it, &mut self.work, &mut hard);
            info.pre_iterations = n;
            cw = hard[..3240].to_vec();
            let _ = self.codes.bch.decode(&mut cw);
            if crc_ok(&cw, 168) {
                good = true;
                break;
            }
        }
        if !good {
            return Err(L1Error::Pre);
        }
        let mut pos = 0;
        let ty = get(&cw, &mut pos, 8);
        let bwt = get(&cw, &mut pos, 1);
        info.s1 = get(&cw, &mut pos, 3) as u8;
        info.s2 = get(&cw, &mut pos, 4) as u8;
        let rep = get(&cw, &mut pos, 1);
        cfg.gi = get(&cw, &mut pos, 3) as u8;
        let papr = get(&cw, &mut pos, 4);
        cfg.l1_mod = get(&cw, &mut pos, 4) as u8;
        let l1cod = get(&cw, &mut pos, 2);
        let l1fec = get(&cw, &mut pos, 2);
        let post_size = get(&cw, &mut pos, 18) as usize;
        let post_info = get(&cw, &mut pos, 18) as usize;
        cfg.pp = get(&cw, &mut pos, 4) as u8 + 1;
        let _txid = get(&cw, &mut pos, 8);
        cfg.cell_id = get(&cw, &mut pos, 16) as u16;
        cfg.network_id = get(&cw, &mut pos, 16) as u16;
        cfg.t2_system_id = get(&cw, &mut pos, 16) as u16;
        cfg.num_t2_frames = get(&cw, &mut pos, 8) as usize;
        cfg.data_symbols = get(&cw, &mut pos, 12) as usize;
        let _regen = get(&cw, &mut pos, 3);
        let post_ext = get(&cw, &mut pos, 1);
        let num_rf = get(&cw, &mut pos, 3);
        let _cur_rf = get(&cw, &mut pos, 3);
        cfg.t2_version = get(&cw, &mut pos, 4) as u8;
        let post_scr = get(&cw, &mut pos, 1);
        cfg.l1_scrambled = cfg.t2_version >= 2 && post_scr != 0;
        cfg.lite = info.s1 == S1_LITE;

        let known = ty == 0
            && bwt == 0
            && (info.s1 == 0 || info.s1 == S1_LITE)
            && (info.s2 >> 1) == 0
            && rep == 0
            && cfg.gi <= 3
            && papr == 0
            && cfg.l1_mod <= 3
            && l1cod == 0
            && l1fec == 0
            && post_ext == 0
            && num_rf == 1
            && post_info == L1POST_INFO
            && cfg.t2_version <= 2;
        if !known {
            return Err(L1Error::Unsupported(format!(
                "L1-pre: type {ty}, S1 {}, S2 {}, GI {}, PAPR {papr}, L1 mod {}, post info {post_info}",
                info.s1, info.s2, cfg.gi, cfg.l1_mod
            )));
        }
        let (n_post, n_punc, cells) = l1post_sizes(cfg.l1_mod);
        if post_size != cells {
            return Err(L1Error::Unsupported(format!("L1-post size {post_size}")));
        }
        let eta = if cfg.l1_mod == 0 {
            1
        } else {
            2 * cfg.l1_mod as usize
        };

        // ---- L1-post
        let (_, post) = l1_demap(&de, post_size);
        let (_, post_n0) = l1_demap(&den, post_size);
        let mut lb = vec![0f32; n_post];
        if cfg.l1_mod >= 2 {
            let mux: &[usize] = if cfg.l1_mod == 2 {
                &L1_MUX16
            } else {
                &L1_MUX64
            };
            let cols = 2 * eta;
            let rows = n_post / cols;
            let mut two = [0f32; 12];
            for r in 0..rows {
                l1_cell_llr(
                    cfg.l1_mod,
                    eta,
                    post[2 * r],
                    post_n0[2 * r],
                    &mut two[..eta],
                );
                l1_cell_llr(
                    cfg.l1_mod,
                    eta,
                    post[2 * r + 1],
                    post_n0[2 * r + 1],
                    &mut two[eta..2 * eta],
                );
                for e in 0..cols {
                    lb[rows * mux[e] + r] = two[e];
                }
            }
        } else {
            for i in 0..post_size {
                l1_cell_llr(
                    cfg.l1_mod,
                    eta,
                    post[i],
                    post_n0[i],
                    &mut lb[i * eta..(i + 1) * eta],
                );
            }
        }
        let order: &[usize] = match cfg.l1_mod {
            2 => &PUNC_POST_16,
            3 => &PUNC_POST_64,
            _ => &PUNC_POST_QPSK,
        };
        let mut c = 0;
        for v in llr.iter_mut().take(350) {
            *v = lb[c];
            c += 1;
        }
        for v in llr.iter_mut().take(7032).skip(350) {
            *v = KNOWN;
        }
        for v in llr.iter_mut().take(7200).skip(7032) {
            *v = lb[c];
            c += 1;
        }
        let mut mark = vec![0u8; 9000];
        puncture(&mut mark, order, n_punc, 25);
        for i in 0..9000 {
            llr[7200 + i] = if mark[i] == 2 {
                0.0
            } else {
                c += 1;
                lb[c - 1]
            };
        }
        good = false;
        for &it in &ITER {
            let (_, n) = self.codes.post.decode(&llr, it, &mut self.work, &mut hard);
            info.post_iterations = n;
            cw = hard[..7200].to_vec();
            let _ = self.codes.bch.decode(&mut cw);
            if cfg.l1_scrambled {
                let mut sr = 0x4A80;
                for b in cw.iter_mut().take(350) {
                    *b ^= prbs15(&mut sr);
                }
            }
            if crc_ok(&cw, L1POST_INFO) {
                good = true;
                break;
            }
        }
        if !good {
            return Err(L1Error::Post);
        }
        let mut pos = 0;
        let _sub_slices = get(&cw, &mut pos, 15);
        info.num_plp = get(&cw, &mut pos, 8) as usize;
        let num_aux = get(&cw, &mut pos, 4);
        get(&cw, &mut pos, 8);
        get(&cw, &mut pos, 3);
        cfg.frequency = get(&cw, &mut pos, 32);
        cfg.plp_id = get(&cw, &mut pos, 8) as u8;
        let plp_type = get(&cw, &mut pos, 3);
        let payload = get(&cw, &mut pos, 5);
        get(&cw, &mut pos, 1);
        get(&cw, &mut pos, 3);
        get(&cw, &mut pos, 8);
        cfg.plp_group_id = get(&cw, &mut pos, 8) as u8;
        cfg.plp_cod = get(&cw, &mut pos, 3) as u8;
        cfg.plp_mod = get(&cw, &mut pos, 3) as u8;
        cfg.plp_rotation = get(&cw, &mut pos, 1) != 0;
        let fec_type = get(&cw, &mut pos, 2);
        let _blocks_max = get(&cw, &mut pos, 10);
        let frame_interval = get(&cw, &mut pos, 8);
        cfg.ti_blocks = get(&cw, &mut pos, 8) as usize;
        let ti_type = get(&cw, &mut pos, 1);
        get(&cw, &mut pos, 1);
        get(&cw, &mut pos, 1);
        get(&cw, &mut pos, 11);
        let plp_mode = get(&cw, &mut pos, 2);
        get(&cw, &mut pos, 1);
        get(&cw, &mut pos, 1);
        get(&cw, &mut pos, 2);
        get(&cw, &mut pos, 30);
        info.frame_idx = get(&cw, &mut pos, 8) as usize;
        get(&cw, &mut pos, 22);
        get(&cw, &mut pos, 22);
        get(&cw, &mut pos, 8);
        get(&cw, &mut pos, 3);
        get(&cw, &mut pos, 8);
        get(&cw, &mut pos, 8);
        let plp_start = get(&cw, &mut pos, 22);
        info.plp_num_blocks = get(&cw, &mut pos, 10) as usize;
        cfg.fec_blocks = info.plp_num_blocks;
        cfg.hem = plp_mode == 2;
        if info.num_plp != 1
            || num_aux != 0
            || plp_type != 1
            || payload != 3
            || fec_type != 0
            || (cfg.plp_cod > 5 && !cfg.lite)
            || cfg.plp_mod > 3
            || frame_interval != 1
            || ti_type != 0
            || plp_start != 0
            || cfg.hem
            || cfg.fec_blocks < 1
        {
            return Err(L1Error::Unsupported(format!(
                "L1-post: {} PLPs, type {plp_type}, payload {payload}, FEC type {fec_type}, mode {plp_mode}",
                info.num_plp
            )));
        }
        Ok((cfg, info))
    }
}
