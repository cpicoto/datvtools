// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto (tezuka_fw DVB-T2)
// Rust port for datvrepeater (C) 2026 cpicoto.

//! A DVB-T2 modulator for the tests: transport stream in, complex baseband at the native rate
//! out. A port of tezuka_fw's `dvbt2_tx.cpp` (BB frames, normal mode) with the coding of
//! [`crate::fec`] and the framing of [`crate::frame`].

use std::sync::Arc;

use rustfft::num_complex::Complex32 as C32;
use rustfft::{Fft, FftPlanner};

use crate::fec::*;
use crate::frame::*;

/// Errors of [`Generator::new`].
pub use crate::frame::FrameError;

pub struct Generator {
    pub frame: Frame,
    fec: PlpFec,
    l1: L1Codes,
    bch: Bch,
    ldpc: Ldpc,
    bitmap: Vec<usize>,
    ci: CellInterleaver,
    l1pre: Vec<C32>,
    p1: Vec<C32>,
    prbs: Vec<u8>,
    crc_tab: [u8; 256],
    crc: u8,
    pkt_pos: usize,
    frame_idx: usize,
    ifft: Arc<dyn Fft<f32>>,
}

impl Generator {
    pub fn new(cfg: &Cfg) -> Result<Self, FrameError> {
        let frame = Frame::new(cfg)?;
        if cfg.hem || cfg.ti_blocks > cfg.fec_blocks {
            return Err(FrameError::Unsupported);
        }
        let fec = PlpFec {
            rate: cfg.plp_cod,
            modulation: cfg.plp_mod,
            rotation: cfg.plp_rotation,
        };
        let l1 = L1Codes::new();
        let l1pre = frame.l1pre_encode(&l1);
        Ok(Self {
            ldpc: Ldpc::new(
                &crate::tables::LDPC_SHORT[cfg.plp_cod as usize],
                fec.k_ldpc(),
            ),
            bitmap: bit_interleaver_map(&fec),
            ci: CellInterleaver::new(&fec, cfg.fec_blocks, cfg.ti_blocks),
            p1: p1_build(if cfg.lite { S1_LITE } else { 0 }, 0),
            prbs: bb_randomiser(fec.k_bch()),
            crc_tab: crc8_table(),
            crc: 0,
            pkt_pos: 0,
            frame_idx: 0,
            bch: Bch::new(),
            ifft: FftPlanner::new().plan_fft_inverse(FFT),
            frame,
            fec,
            l1,
            l1pre,
        })
    }

    /// Transport stream bytes one T2 frame carries.
    pub fn frame_bytes(&self) -> usize {
        self.frame.cfg.fec_blocks * (self.fec.k_bch() - 80) / 8
    }

    /// Samples of one T2 frame at the native rate.
    pub fn frame_samples(&self) -> usize {
        P1_LEN + self.frame.symbols * (FFT + self.frame.cfg.guard_samples())
    }

    /// The cells of the next T2 frame, frequency interleaved, from `frame_bytes()` bytes of a
    /// continuous 188-byte packet stream.
    pub fn frame_cells(&mut self, ts: &[u8]) -> Vec<C32> {
        let kbch = self.fec.k_bch();
        let dfl = kbch - 80;
        let blocks = self.frame.cfg.fec_blocks;
        let cpb = self.fec.cells_per_block();
        let bpc = self.fec.bits_per_cell();
        let mut plp = Vec::with_capacity(blocks * cpb);
        let mut tsi = 0usize;
        let mut cw = vec![0u8; N_LDPC];
        let mut labels = vec![0u16; cpb];
        let mut cells = Vec::new();
        for _ in 0..blocks {
            // BB frame
            let mut by = vec![0u8; kbch / 8];
            let mut hdr = [0u8; 80];
            let syncd = if self.pkt_pos != 0 {
                (188 - self.pkt_pos) * 8
            } else {
                0
            };
            let mut put = |pos: usize, v: u32, n: usize| {
                for i in 0..n {
                    hdr[pos + i] = ((v >> (n - 1 - i)) & 1) as u8;
                }
            };
            put(0, 3, 2); // TS
            put(2, 1, 1); // single stream
            put(3, 1, 1); // CCM
            put(16, 188 * 8, 16);
            put(32, dfl as u32, 16);
            put(48, 0x47, 8);
            put(56, syncd as u32, 16);
            let c = crc8_bits(&hdr[..72]);
            for i in 0..8 {
                hdr[72 + i] = (c >> (7 - i)) & 1;
            }
            for i in 0..10 {
                by[i] = hdr[i * 8..i * 8 + 8].iter().fold(0u8, |v, &b| (v << 1) | b);
            }
            for i in 0..dfl / 8 {
                let b = ts[tsi];
                tsi += 1;
                if self.pkt_pos == 0 {
                    by[10 + i] = self.crc;
                    self.crc = 0;
                } else {
                    by[10 + i] = b;
                    self.crc = self.crc_tab[(self.crc ^ b) as usize];
                }
                self.pkt_pos = (self.pkt_pos + 1) % 188;
            }
            // scramble, BCH, LDPC
            for i in 0..kbch {
                cw[i] = ((by[i >> 3] >> (7 - (i & 7))) & 1) ^ self.prbs[i];
            }
            self.bch.encode(&mut cw, kbch);
            self.ldpc.encode(&mut cw);
            for (c, l) in labels.iter_mut().enumerate() {
                let mut v = 0u16;
                for p in 0..bpc {
                    v = (v << 1) | cw[self.bitmap[c * bpc + p]] as u16;
                }
                *l = v;
            }
            qam_map_block(&self.fec, &labels, &mut cells);
            plp.extend_from_slice(&cells);
        }
        let il: Vec<C32> = self.ci.from.iter().map(|&i| plp[i as usize]).collect();
        let post = self.frame.l1post_encode(&self.l1, self.frame_idx);
        let mapped = self.frame.frame_map(&self.l1pre, &post, &il);
        let mut out = vec![C32::new(0.0, 0.0); self.frame.frame_cells];
        let mut pos = 0;
        for l in 0..self.frame.symbols {
            let n = self.frame.symbol_size(l);
            self.frame
                .freq_interleave_sym(l, &mapped[pos..pos + n], &mut out[pos..pos + n]);
            pos += n;
        }
        self.frame_idx = (self.frame_idx + 1) % self.frame.cfg.num_t2_frames;
        out
    }

    /// Complex baseband of the next T2 frame: P1, then the P2 and data symbols with their guard
    /// intervals, about unit mean power.
    pub fn frame_iq(&mut self, ts: &[u8]) -> Vec<C32> {
        let cells = self.frame_cells(ts);
        let gi = self.frame.cfg.guard_samples();
        let scale = 5.0 / (27.0 * K_TOTAL as f32).sqrt();
        let mut out = Vec::with_capacity(self.frame_samples());
        out.extend_from_slice(&self.p1);
        let mut car = vec![C32::new(0.0, 0.0); K_TOTAL];
        let mut buf = vec![C32::new(0.0, 0.0); FFT];
        let mut pos = 0;
        for l in 0..self.frame.symbols {
            pos += self.frame.symbol_carriers(l, &cells[pos..], &mut car);
            buf.fill(C32::new(0.0, 0.0));
            for (k, &v) in car.iter().enumerate() {
                let bin = (k as i64 - 852).rem_euclid(FFT as i64) as usize;
                buf[bin] = v;
            }
            self.ifft.process(&mut buf);
            for v in buf.iter_mut() {
                *v *= scale;
            }
            out.extend_from_slice(&buf[FFT - gi..]);
            out.extend_from_slice(&buf);
        }
        out
    }
}

/// A configuration like the WW7ATS boards send: 2K, PP7 or PP4 as the guard interval allows.
pub fn default_cfg(plp_mod: u8, plp_cod: u8, gi: u8, data_symbols: usize) -> Cfg {
    let mut c = Cfg {
        plp_mod,
        plp_cod,
        gi,
        pp: match gi {
            0 => 7,
            1 => 4,
            2 => 2,
            _ => 1,
        },
        l1_mod: 1,
        data_symbols,
        num_t2_frames: 2,
        t2_version: 2,
        fec_blocks: 1,
        frequency: 435_250_000,
        ..Default::default()
    };
    c.fec_blocks = Frame::max_fec_blocks(&c).max(1);
    c
}
