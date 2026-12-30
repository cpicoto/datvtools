// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Kristijonas Adomaitis and OnAir contributors
// Rust port for datvrepeater (C) 2026 cpicoto. Based on OnAir by Kristijonas Adomaitis - https://on-air.dev

//! Receive-side channel decoder (`core/src/dvbt/dvbt_fec.cpp`): equalised data cells in, MPEG
//! transport stream packets out. Symbol and bit de-interleaving, demapping, depuncturing with a
//! blind puncturing-phase search, Viterbi, byte and packet sync, Forney de-interleaving,
//! Reed-Solomon and de-randomising.
//!
//! Not ported: the DVB-H in-depth interleaver (annex F) and the GPU / 8-bit SIMD Viterbi paths.

use rustfft::num_complex::Complex32 as C32;

use crate::coding::*;
use crate::params::*;
use crate::pool::Pool;
use crate::rs::DVBT;
use crate::viterbi::Viterbi;

/// Decoder counters.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FecStats {
    /// RS blocks decoded.
    pub packets: u64,
    /// Blocks without errors.
    pub rs_clean: u64,
    /// Blocks corrected.
    pub rs_corrected: u64,
    /// Blocks RS could not repair.
    pub rs_failed: u64,
    /// Bytes corrected in total.
    pub bytes_corrected: u64,
    /// Symbols pushed.
    pub symbols: u64,
    /// The puncturing phase is chosen.
    pub phase_locked: bool,
    /// Byte / packet alignment found.
    pub sync_locked: bool,
    /// Chosen puncturing phase.
    pub punct_phase: usize,
    /// Normalised path metric of the last block (1 = noiseless).
    pub viterbi_margin: f64,
}

/// Symbols decoded at a time.
const BLOCK_SYMBOLS: usize = 16;

/// DVB-T channel decoder.
pub struct FecDecoder {
    p: Params,
    lp: bool,
    st: FecStats,
    llr_queue: Vec<f32>,
    carry: Vec<i8>,
    bits: Vec<u8>,
    bit_offset: Option<usize>,
    after: Vec<u8>,
    deint: ConvInterleaver,
    group_idx: usize,
    have_group: bool,
    warm: usize,
    out: Vec<u8>,
    sync_misses: u32,
    sync_searches: u32,
    /// The symbols of the block to come: cells, noise, whether the symbol is odd.
    queue_cells: Vec<C32>,
    queue_n0: Vec<f32>,
    queue_odd: Vec<bool>,
    demappers: Pool<(), Demap, Vec<f32>>,
    viterbi: Viterbi,
    // scratch
    soft: Vec<i8>,
    window: Vec<i8>,
    dec: Vec<u8>,
}

impl Default for FecDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl FecDecoder {
    /// New decoder (configure before pushing).
    pub fn new() -> Self {
        Self {
            p: Params::default(),
            lp: false,
            st: FecStats::default(),
            llr_queue: Vec::new(),
            carry: Vec::new(),
            bits: Vec::new(),
            bit_offset: None,
            after: Vec::new(),
            deint: ConvInterleaver::new(true),
            group_idx: 0,
            have_group: false,
            warm: 0,
            out: Vec::new(),
            sync_misses: 0,
            sync_searches: 0,
            queue_cells: Vec::new(),
            queue_n0: Vec::new(),
            queue_odd: Vec::new(),
            demappers: Pool::new(demap_symbols),
            viterbi: Viterbi::default(),
            soft: Vec::new(),
            window: Vec::new(),
            dec: Vec::new(),
        }
    }

    /// Sets the parameters (resets the decoder when they change).
    pub fn configure(&mut self, p: &Params) {
        if !p.same_coding(&self.p) || p.mode != self.p.mode {
            self.p = *p;
            self.reset();
        } else {
            self.p = *p;
        }
    }

    /// Hierarchical modes: decode the low-priority stream instead.
    pub fn set_low_priority(&mut self, lp: bool) {
        if lp != self.lp {
            self.lp = lp;
            self.reset();
        }
    }

    /// Back to the start (keeps the parameters).
    pub fn reset(&mut self) {
        self.st = FecStats::default();
        self.clear_queue();
        self.llr_queue.clear();
        self.carry.clear();
        self.bits.clear();
        self.after.clear();
        self.out.clear();
        self.bit_offset = None;
        self.deint = ConvInterleaver::new(true);
        self.group_idx = 0;
        self.have_group = false;
        self.warm = 0;
        self.sync_misses = 0;
        self.sync_searches = 0;
    }

    /// Counters.
    pub fn stats(&self) -> &FecStats {
        &self.st
    }

    /// Parameters in use.
    pub fn params(&self) -> &Params {
        &self.p
    }

    /// One OFDM symbol's data cells in carrier order with their noise variance; `sym_idx` 0..67.
    pub fn push_symbol(&mut self, cells: &[C32], n0: &[f32], sym_idx: usize) {
        let ns = data_carriers(self.p.mode);
        if interleaver_symbols(&self.p) != 1 || cells.len() < ns || n0.len() < ns {
            return; // in-depth interleaver (DVB-H) not supported
        }
        self.queue_cells.extend_from_slice(&cells[..ns]);
        self.queue_n0.extend_from_slice(&n0[..ns]);
        self.queue_odd.push(sym_idx & 1 == 1);
        self.st.symbols += 1;
        // decode in blocks of 16 symbols (the carry gives the trellis its history)
        if self.queue_odd.len() >= BLOCK_SYMBOLS {
            self.demap_queue();
            self.process();
        }
    }

    /// The queued symbols as LLRs in coded order; several threads share them.
    fn demap_queue(&mut self) {
        let ns = data_carriers(self.p.mode);
        let v = bits_per_cell(self.p.modulation);
        let m = match (self.p.hier != 0, self.lp) {
            (false, _) => v,
            (true, true) => v - 2,
            (true, false) => 2,
        };
        let part = BLOCK_SYMBOLS / 4;
        let jobs = self
            .queue_odd
            .chunks(part)
            .zip(self.queue_cells.chunks(part * ns))
            .zip(self.queue_n0.chunks(part * ns))
            .map(|((odd, cells), n0)| Demap {
                p: self.p,
                lp: self.lp,
                llrs: ns * m,
                odd: odd.to_vec(),
                cells: cells.to_vec(),
                n0: n0.to_vec(),
            })
            .collect();
        for llr in self.demappers.run(jobs) {
            self.llr_queue.extend_from_slice(&llr);
        }
        self.clear_queue();
    }

    fn clear_queue(&mut self) {
        self.queue_cells.clear();
        self.queue_n0.clear();
        self.queue_odd.clear();
    }

    /// Appends the decoded 188-byte packets (transport_error_indicator set on unrepaired ones).
    pub fn take_packets(&mut self, out: &mut Vec<u8>) {
        out.append(&mut self.out);
    }

    fn process(&mut self) {
        let rate = if self.p.hier != 0 && self.lp {
            self.p.cr_lp
        } else {
            self.p.cr_hp
        };
        let k = punct_len(rate);
        if self.llr_queue.is_empty() {
            return;
        }
        let mean = self.llr_queue.iter().map(|x| x.abs() as f64).sum::<f64>()
            / self.llr_queue.len() as f64;
        let target = 22.0;
        let scale = (40.0f64).min(target / mean.max(1e-6)) as f32;
        if !self.st.phase_locked {
            // the puncturing phase against the symbol stream is unknown: pick the best of k
            let (mut best_metric, mut best_phase) = (i64::MIN, 0);
            let mut s = Vec::new();
            let mut b = Vec::new();
            for ph in 0..k {
                depuncture(&self.llr_queue, rate, ph, scale, &mut s);
                let metric = self.viterbi.decode(&s, &mut b);
                if metric > best_metric {
                    best_metric = metric;
                    best_phase = ph;
                }
            }
            self.st.punct_phase = best_phase;
            self.st.phase_locked = true;
        }
        depuncture(
            &self.llr_queue,
            rate,
            self.st.punct_phase,
            scale,
            &mut self.soft,
        );
        const L: usize = 192;
        self.window.clear();
        self.window.extend_from_slice(&self.carry);
        self.window.extend_from_slice(&self.soft);
        let steps = self.window.len() / 2;
        let metric = self.viterbi.decode(&self.window, &mut self.dec);
        self.st.viterbi_margin = if steps > 0 {
            metric as f64 / (steps as f64 * 2.0 * target)
        } else {
            0.0
        };
        let from = if self.carry.is_empty() { 0 } else { L };
        let to = steps.saturating_sub(L);
        if to > from {
            self.bits.extend_from_slice(&self.dec[from..to]);
        }
        let keep = (self.window.len() / 2).min(2 * L);
        self.carry.clear();
        self.carry
            .extend_from_slice(&self.window[self.window.len() - 2 * keep..]);
        self.llr_queue.clear();

        // ---- bits -> bytes: find the byte phase and the sync position
        if self.bit_offset.is_none() {
            if self.bits.len() >= 8 * 204 * 12 {
                let (mut best_off, mut best_pos, mut best_score) = (None, 0usize, 0usize);
                for off in 0..8 {
                    let nbytes = (self.bits.len() - off) / 8;
                    let by: Vec<u8> = (0..nbytes)
                        .map(|i| pack8(&self.bits[off + 8 * i..off + 8 * i + 8]))
                        .collect();
                    for pos in 0..204 {
                        let (mut score, mut total) = (0usize, 0usize);
                        let mut i = pos;
                        while i < nbytes {
                            total += 1;
                            score += usize::from(by[i] == 0x47 || by[i] == 0xB8);
                            i += 204;
                        }
                        if total >= 8 && score > best_score {
                            best_score = score;
                            best_off = Some(off);
                            best_pos = pos;
                        }
                    }
                }
                let ok = best_off.is_some_and(|off| {
                    best_score >= 8 && best_score * 4 >= 3 * ((self.bits.len() - off) / 8 / 204)
                });
                if let (true, Some(off)) = (ok, best_off) {
                    self.bit_offset = Some(off);
                    self.bits.drain(..off + 8 * best_pos);
                    self.st.sync_locked = true;
                    self.sync_searches = 0;
                    self.deint = ConvInterleaver::new(true);
                    self.warm = 12;
                    self.after.clear();
                    // the old scrambling group no longer lines up: wait for the next 0xB8
                    self.group_idx = 0;
                    self.have_group = false;
                } else if self.bits.len() > 8 * 204 * 40 {
                    let n = self.bits.len() - 8 * 204 * 20;
                    self.bits.drain(..n);
                    self.sync_searches += 1;
                    if self.sync_searches >= 32 {
                        // the phase may have been picked on noise: pick it again
                        self.sync_searches = 0;
                        self.st.phase_locked = false;
                        self.carry.clear();
                    }
                }
            }
            if self.bit_offset.is_none() {
                return;
            }
        }
        // whole 12-byte groups (the de-interleaver has 12 branches)
        let nb = self.bits.len() / 8 / 12 * 12;
        if nb == 0 {
            return;
        }
        let by: Vec<u8> = (0..nb)
            .map(|i| pack8(&self.bits[8 * i..8 * i + 8]))
            .collect();
        self.bits.drain(..nb * 8);
        let mut di = vec![0u8; nb];
        self.deint.process(&by, &mut di);
        self.after.extend_from_slice(&di);
        let mut pos = 0;
        while self.after.len() - pos >= 204 {
            if self.warm > 0 {
                self.warm -= 1;
                pos += 204;
                continue;
            }
            let blk = &mut self.after[pos..pos + 204];
            let sync_byte_ok = blk[0] == 0x47 || blk[0] == 0xB8;
            let r = DVBT.decode(blk, false);
            self.st.packets += 1;
            let mut pkt = [0u8; 188];
            pkt.copy_from_slice(&blk[..188]);
            if r < 0 {
                self.st.rs_failed += 1;
                pkt[1] |= 0x80;
            } else if r == 0 {
                self.st.rs_clean += 1;
            } else {
                self.st.rs_corrected += 1;
                self.st.bytes_corrected += r as u64;
            }
            // 0xB8 marks the first packet of a scrambling group
            if r >= 0 && pkt[0] == 0xB8 {
                self.group_idx = 0;
                self.have_group = true;
            } else if self.have_group {
                self.group_idx = (self.group_idx + 1) % 8;
            }
            if self.have_group {
                descramble_packet(&mut pkt, self.group_idx);
                if r < 0 {
                    pkt[1] |= 0x80;
                }
                self.out.extend_from_slice(&pkt);
            }
            // sync is lost only when the alignment is gone, not when blocks merely fail
            if r >= 0 || sync_byte_ok {
                self.sync_misses = 0;
            } else {
                self.sync_misses += 1;
                if self.sync_misses > 100 {
                    self.st.sync_locked = false;
                    self.bit_offset = None;
                    self.bits.clear();
                    self.after.clear();
                    self.sync_misses = 0;
                    self.st.phase_locked = false;
                    self.carry.clear();
                    return;
                }
            }
            pos += 204;
        }
        self.after.drain(..pos);
    }
}

/// Some symbols to demap: cells in carrier order and their noise.
struct Demap {
    p: Params,
    lp: bool,
    /// LLRs a symbol gives.
    llrs: usize,
    odd: Vec<bool>,
    cells: Vec<C32>,
    n0: Vec<f32>,
}

/// The LLRs of the symbols in coded order.
fn demap_symbols(_: &mut (), job: Demap) -> Vec<f32> {
    let p = &job.p;
    let ns = data_carriers(p.mode);
    let v = bits_per_cell(p.modulation);
    let mut c2 = vec![C32::new(0.0, 0.0); ns];
    let mut n2 = vec![0.0; ns];
    let mut full = vec![0.0; ns * v];
    let mut out = vec![0.0; job.odd.len() * job.llrs];
    for (((&odd, cells), n0), out) in job
        .odd
        .iter()
        .zip(job.cells.chunks_exact(ns))
        .zip(job.n0.chunks_exact(ns))
        .zip(out.chunks_exact_mut(job.llrs))
    {
        symbol_deinterleave(p.mode, odd, cells, n0, &mut c2, &mut n2);
        demap(&c2, &n2, p.modulation, p.hier, &mut full);
        if p.hier == 0 {
            bit_deinterleave(&full, p.modulation, ns, out);
        } else if job.lp {
            bit_deinterleave_lp(&full, p.modulation, ns, out);
        } else {
            let hp: Vec<f32> = full.chunks_exact(v).flat_map(|w| [w[0], w[1]]).collect();
            bit_deinterleave(&hp, QPSK, ns, out);
        }
    }
    out
}

fn pack8(b: &[u8]) -> u8 {
    b.iter().fold(0u8, |v, &x| (v << 1) | (x & 1))
}

/// Hierarchical LP stream: (v - 2) LLRs per word, in coded order.
pub fn bit_deinterleave_lp(input: &[f32], modulation: u8, words: usize, out: &mut [f32]) {
    const OFF: [usize; 6] = [0, 63, 105, 42, 21, 84];
    let v = bits_per_cell(modulation);
    let u = v - 2;
    let lp_branch = |j: usize| (j % u) / (u / 2) + 2 * (j % (u / 2)) + 2;
    let mut b = 0;
    while b + 126 <= words {
        for i in 0..126 {
            for j in 0..u {
                let e = lp_branch(j);
                out[(b + i) * u + j] = input[(b + (i + 126 - OFF[e]) % 126) * v + e];
            }
        }
        b += 126;
    }
}
