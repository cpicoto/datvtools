// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Kristijonas Adomaitis and OnAir contributors
// Rust port for datvrepeater (C) 2026 cpicoto. Based on OnAir by Kristijonas Adomaitis - https://on-air.dev

//! DVB-T signal generator (`core/src/dvbt/dvbt_gen.cpp`), for tests and for checking a receiver
//! chain without a transmitter: transport packets in, complex baseband at the native rate out.
//! Non-hierarchical modes only.

use std::collections::VecDeque;
use std::sync::Arc;

use rustfft::num_complex::Complex32 as C32;
use rustfft::{Fft, FftPlanner};

use crate::coding::*;
use crate::params::*;
use crate::rs::DVBT;
use crate::tables::*;

/// Supplies one 188-byte packet at a time.
pub type PacketSource = Box<dyn FnMut(&mut [u8; 188]) + Send>;

/// A transport stream with PAT, PMT and an SDT naming `name`, plus private data and null packets.
pub fn test_ts_source(seed: u32, service_id: u16, name: &str) -> PacketSource {
    let crc = |d: &[u8]| -> u32 {
        let mut c = 0xFFFF_FFFFu32;
        for &b in d {
            c ^= (b as u32) << 24;
            for _ in 0..8 {
                c = if c & 0x8000_0000 != 0 {
                    (c << 1) ^ 0x04C1_1DB7
                } else {
                    c << 1
                };
            }
        }
        c
    };
    let section = |mut body: Vec<u8>| {
        let len = body.len() - 3 + 4;
        body[1] = (body[1] & 0xF0) | ((len >> 8) as u8 & 0x0F);
        body[2] = len as u8;
        let c = crc(&body);
        body.extend_from_slice(&c.to_be_bytes());
        body
    };
    let sid = service_id.to_be_bytes();
    let pat = section(vec![
        0x00, 0xB0, 0, 0x00, 0x01, 0xC1, 0x00, 0x00, sid[0], sid[1], 0xE1, 0x00,
    ]);
    let pmt = section(vec![
        0x02, 0xB0, 0, sid[0], sid[1], 0xC1, 0x00, 0x00, 0xE1, 0x01, 0xF0, 0x00, 0x06, 0xE1, 0x01,
        0xF0, 0x00,
    ]);
    let prov = b"OnAir";
    let mut desc = vec![
        0x48,
        (3 + prov.len() + name.len()) as u8,
        0x01,
        prov.len() as u8,
    ];
    desc.extend_from_slice(prov);
    desc.push(name.len() as u8);
    desc.extend_from_slice(name.as_bytes());
    let mut sdt = vec![
        0x42,
        0xF0,
        0,
        0x00,
        0x01,
        0xC1,
        0x00,
        0x00,
        0x23,
        0x10,
        0xFF,
        sid[0],
        sid[1],
        0xFC,
        0x80 | (desc.len() >> 8) as u8,
        desc.len() as u8,
    ];
    sdt.extend_from_slice(&desc);
    let secs = [pat, pmt, section(sdt)];
    let mut rng = seed.max(1);
    let mut n = 0u32;
    let mut cc = [0u8; 4];
    Box::new(move |pkt: &mut [u8; 188]| {
        let i = n;
        n = n.wrapping_add(1);
        let pids = [0x0000u16, 0x0100, 0x0011];
        if i % 60 < 3 {
            let k = (i % 60) as usize;
            pkt.fill(0xFF);
            pkt[0] = 0x47;
            pkt[1] = 0x40 | (pids[k] >> 8) as u8;
            pkt[2] = pids[k] as u8;
            pkt[3] = 0x10 | (cc[k] & 15);
            cc[k] = cc[k].wrapping_add(1);
            pkt[4] = 0;
            let l = secs[k].len().min(183);
            pkt[5..5 + l].copy_from_slice(&secs[k][..l]);
            return;
        }
        if i.is_multiple_of(7) {
            pkt[0] = 0x47;
            pkt[1] = 0x01;
            pkt[2] = 0x01;
            pkt[3] = 0x10 | (cc[3] & 15);
            cc[3] = cc[3].wrapping_add(1);
            for b in pkt[4..].iter_mut() {
                rng ^= rng << 13;
                rng ^= rng >> 17;
                rng ^= rng << 5;
                *b = rng as u8;
            }
            return;
        }
        pkt.fill(0xFF);
        pkt[0] = 0x47;
        pkt[1] = 0x1F;
        pkt[2] = 0xFF;
        pkt[3] = 0x10;
    })
}

/// DVB-T modulator.
pub struct Generator {
    p: Params,
    n: usize,
    g: usize,
    k: usize,
    sym: usize,
    frame: usize,
    src: PacketSource,
    ci: ConvInterleaver,
    enc: InnerEncoder,
    coded: Vec<u8>,
    words: VecDeque<u8>,
    tps_val: Vec<f32>,
    carriers: Vec<C32>,
    ifft: Arc<dyn Fft<f32>>,
}

impl Generator {
    /// New generator (non-hierarchical `p`).
    pub fn new(p: Params, src: PacketSource) -> Self {
        let n = fft_n(p.mode);
        Self {
            p,
            n,
            g: guard_samples(p.mode, p.guard),
            k: carriers_k(p.mode),
            sym: 0,
            frame: 0,
            src,
            ci: ConvInterleaver::new(false),
            enc: InnerEncoder::new(p.cr_hp),
            coded: Vec::new(),
            words: VecDeque::new(),
            tps_val: vec![1.0; tps_carriers(p.mode).len()],
            carriers: vec![C32::new(0.0, 0.0); carriers_k(p.mode)],
            ifft: FftPlanner::new().plan_fft_inverse(n),
        }
    }

    fn code_group(&mut self) {
        let mut ts = [0u8; 8 * 188];
        for i in 0..8 {
            let mut pkt = [0u8; 188];
            (self.src)(&mut pkt);
            pkt[0] = 0x47;
            ts[i * 188..(i + 1) * 188].copy_from_slice(&pkt);
        }
        let mut sc = [0u8; 8 * 188];
        scramble(&ts, &mut sc);
        let mut rs = [0u8; 8 * 204];
        for i in 0..8 {
            DVBT.encode(&sc[i * 188..(i + 1) * 188], &mut rs[i * 204..(i + 1) * 204]);
        }
        let mut il = [0u8; 8 * 204];
        self.ci.process(&rs, &mut il);
        let bits: Vec<u8> = il
            .iter()
            .flat_map(|&b| (0..8).map(move |j| (b >> (7 - j)) & 1))
            .collect();
        self.enc.encode(&bits, &mut self.coded);
    }

    fn refill(&mut self) {
        self.code_group();
        let m = bits_per_cell(self.p.modulation);
        let blk = 126 * m;
        let use_n = self.coded.len() / blk * blk;
        if use_n > 0 {
            let words = bit_interleave(&self.coded[..use_n], self.p.modulation);
            self.words.extend(words);
            self.coded.drain(..use_n);
        }
    }

    /// One OFDM symbol with its guard interval (N + G samples, about unit mean power).
    pub fn next_symbol(&mut self, out: &mut Vec<C32>) {
        let nd = data_carriers(self.p.mode);
        while self.words.len() < nd {
            self.refill();
        }
        let words: Vec<u8> = self.words.drain(..nd).collect();
        let cells = map_symbol(&words, self.p.modulation, self.p.hier);
        let h = symbol_permutation(self.p.mode);
        let mut inter = vec![C32::new(0.0, 0.0); nd];
        if self.sym % 2 == 1 {
            for q in 0..nd {
                inter[q] = cells[h[q]];
            }
        } else {
            for q in 0..nd {
                inter[h[q]] = cells[q];
            }
        }
        let roles = carrier_roles(self.p.mode, self.sym);
        let tps_k = tps_carriers(self.p.mode);
        let tps = tps_bits(&self.p, self.frame);
        let w = prbs_w();
        let mut di = 0;
        for kk in 0..self.k {
            match roles[kk] {
                0 => {
                    self.carriers[kk] = inter[di];
                    di += 1;
                }
                1 | 2 => self.carriers[kk] = C32::new(pilot_value(kk), 0.0),
                _ => {}
            }
        }
        for (i, &kk) in tps_k.iter().enumerate() {
            if self.sym == 0 {
                self.tps_val[i] = if w[kk] != 0 { -1.0 } else { 1.0 };
            } else if tps[self.sym] != 0 {
                self.tps_val[i] = -self.tps_val[i];
            }
            self.carriers[kk] = C32::new(self.tps_val[i], 0.0);
        }
        let n = self.n;
        let mut x = vec![C32::new(0.0, 0.0); n];
        let kc = (self.k - 1) / 2;
        for kk in 0..self.k {
            let idx = (kk as i64 - kc as i64).rem_euclid(n as i64) as usize;
            x[idx] = self.carriers[kk];
        }
        self.ifft.process(&mut x);
        let scale = 1.0 / (self.k as f32 * 1.04).sqrt();
        out.clear();
        out.extend(x[n - self.g..].iter().map(|v| v * scale));
        out.extend(x.iter().map(|v| v * scale));
        self.sym += 1;
        if self.sym == SYMBOLS_PER_FRAME {
            self.sym = 0;
            self.frame = (self.frame + 1) % 4;
        }
    }

    /// Samples per symbol (N + G).
    pub fn symbol_len(&self) -> usize {
        self.n + self.g
    }
}
