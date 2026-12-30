// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto (tezuka_fw DVB-T2)
// Rust port for datvrepeater (C) 2026 cpicoto.

//! The receive back end: the equalised cells of one T2 frame to transport stream packets
//! (`dvbt2_rx_frame` of tezuka_fw's `dvbt2_rx.cpp`): frequency de-interleaver, frame de-mapper,
//! cell / time de-interleaver, soft de-mapper, LDPC, BCH, BB de-scrambler, BB frames to packets.

use rustfft::num_complex::Complex32 as C32;

use crate::fec::*;
use crate::frame::*;

/// Counters of one frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FrameStats {
    pub blocks: usize,
    /// Blocks not decoded (LDPC and BCH both failed).
    pub bad_blocks: usize,
    pub ldpc_iterations: usize,
    pub bch_corrected: usize,
    /// BBHEADER CRC-8 failures among the decoded blocks.
    pub bad_headers: usize,
    pub packets: usize,
    /// Packets whose CRC-8 did not match.
    pub crc_errors: usize,
}

struct BlockResult {
    /// The BB frame, de-scrambled, when BCH could correct the block.
    bits: Option<Vec<u8>>,
    iterations: usize,
    corrected: usize,
}

pub struct BackEnd {
    pub frame: Frame,
    fec: PlpFec,
    ldpc: Ldpc,
    bch: Bch,
    works: Vec<LdpcWork>,
    /// Threads that share the FEC blocks of a frame (the caller's included).
    pub threads: usize,
    bitmap: Vec<usize>,
    ci: CellInterleaver,
    ax: AxisMap,
    prbs: Vec<u8>,
    crc_tab: [u8; 256],
    /// Byte position in the packet being assembled, `None` until a BB header says where.
    pkt_pos: Option<usize>,
    pkt: Vec<u8>,
    crc: u8,
    /// The CRC-8 of the next packet header checks `held`.
    have_prev: bool,
    /// The last packet, kept until the CRC-8 after it arrives; on a mismatch it goes out with
    /// the transport error indicator set.
    held: Option<Vec<u8>>,
    pub max_iterations: usize,
}

impl BackEnd {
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
        Ok(Self {
            ldpc: Ldpc::new(
                &crate::tables::LDPC_SHORT[cfg.plp_cod as usize],
                fec.k_ldpc(),
            ),
            bch: Bch::new(),
            works: vec![LdpcWork::default()],
            threads: std::thread::available_parallelism()
                .map(|n| n.get().min(4))
                .unwrap_or(1),
            bitmap: bit_interleaver_map(&fec),
            ci: CellInterleaver::new(&fec, cfg.fec_blocks, cfg.ti_blocks),
            ax: AxisMap::new(cfg.plp_mod),
            prbs: bb_randomiser(fec.k_bch()),
            crc_tab: crc8_table(),
            pkt_pos: None,
            pkt: Vec::with_capacity(188),
            crc: 0,
            have_prev: false,
            held: None,
            max_iterations: 50,
            frame,
            fec,
        })
    }

    /// Forget the packet in progress (after a gap in the signal).
    pub fn resync(&mut self) {
        self.pkt_pos = None;
        self.pkt.clear();
        self.have_prev = false;
    }

    /// One T2 frame: `cells` are `frame_cells` equalised data cells in transmission order (as
    /// they come off the carriers, symbol after symbol), `n0` their noise variance per real
    /// dimension. Whole 188-byte packets are appended to `ts`.
    pub fn decode_frame(&mut self, cells: &[C32], n0: &[f32], ts: &mut Vec<u8>) -> FrameStats {
        let f = &self.frame;
        let mut de = vec![C32::new(0.0, 0.0); f.frame_cells];
        let mut den = vec![0f32; f.frame_cells];
        let mut pos = 0;
        for l in 0..f.symbols {
            let n = f.symbol_size(l);
            f.freq_deinterleave_sym(l, &cells[pos..pos + n], &mut de[pos..pos + n]);
            f.freq_deinterleave_sym(l, &n0[pos..pos + n], &mut den[pos..pos + n]);
            pos += n;
        }
        let mut plp = vec![C32::new(0.0, 0.0); f.plp_cells];
        let mut plpn = vec![0f32; f.plp_cells];
        f.frame_demap(&de, &mut plp);
        f.frame_demap(&den, &mut plpn);
        // past the cell / time interleaver: FEC-block order
        let mut blk = vec![C32::new(0.0, 0.0); f.plp_cells];
        let mut blkn = vec![0f32; f.plp_cells];
        for (i, &src) in self.ci.from.iter().enumerate() {
            blk[src as usize] = plp[i];
            blkn[src as usize] = plpn[i];
        }
        let cpb = self.fec.cells_per_block();
        let kbch = self.fec.k_bch();
        let blocks = f.cfg.fec_blocks;
        let mut st = FrameStats {
            blocks,
            ..Default::default()
        };
        // the FEC blocks do not depend on each other: share them out over the threads
        let threads = self.threads.clamp(1, blocks);
        while self.works.len() < threads {
            self.works.push(LdpcWork::default());
        }
        let next = std::sync::atomic::AtomicUsize::new(0);
        let results: Vec<std::sync::Mutex<Option<BlockResult>>> =
            (0..blocks).map(|_| std::sync::Mutex::new(None)).collect();
        {
            let (fec, ax, bitmap, ldpc, bch, prbs, max_it) = (
                &self.fec,
                &self.ax,
                &self.bitmap,
                &self.ldpc,
                &self.bch,
                &self.prbs,
                self.max_iterations,
            );
            let (blk, blkn, results, next) = (&blk, &blkn, &results, &next);
            let work = |w: &mut LdpcWork| {
                let mut llr_lab = vec![0f32; N_LDPC];
                let mut llr = vec![0f32; N_LDPC];
                let mut hard = vec![0u8; N_LDPC];
                loop {
                    let b = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if b >= blocks {
                        break;
                    }
                    let r = b * cpb..(b + 1) * cpb;
                    qam_demap_block(fec, ax, &blk[r.clone()], &blkn[r], &mut llr_lab);
                    for (p, &m) in bitmap.iter().enumerate() {
                        llr[m] = llr_lab[p].clamp(-40.0, 40.0);
                    }
                    let (_ok, it) = ldpc.decode(&llr, max_it, w, &mut hard);
                    let cw = &mut hard[..kbch + BCH_PARITY];
                    let res = match bch.decode(cw) {
                        Some(n) => {
                            for (c, &p) in cw.iter_mut().zip(prbs.iter()) {
                                *c ^= p;
                            }
                            BlockResult {
                                bits: Some(cw[..kbch].to_vec()),
                                iterations: it,
                                corrected: n,
                            }
                        }
                        None => BlockResult {
                            bits: None,
                            iterations: it,
                            corrected: 0,
                        },
                    };
                    if let Ok(mut slot) = results[b].lock() {
                        *slot = Some(res);
                    }
                }
            };
            let (first, rest) = self.works.split_at_mut(1);
            std::thread::scope(|sc| {
                for w in rest.iter_mut().take(threads - 1) {
                    sc.spawn(|| work(w));
                }
                work(&mut first[0]);
            });
        }
        for slot in results {
            let res = slot.into_inner().ok().flatten();
            let Some(res) = res else {
                st.bad_blocks += 1;
                self.resync();
                continue;
            };
            st.ldpc_iterations += res.iterations;
            let Some(cw) = res.bits else {
                st.bad_blocks += 1;
                self.resync();
                continue;
            };
            st.bch_corrected += res.corrected;
            if crc8_bits(&cw[..72]) != bits_to(&cw[72..80]) as u8 {
                st.bad_headers += 1;
                self.resync();
                continue;
            }
            let dfl = bits_to(&cw[32..48]) as usize;
            let syncd = bits_to(&cw[56..72]) as usize;
            let ts_gs = bits_to(&cw[0..2]);
            if ts_gs != 3 || dfl > kbch - 80 || !dfl.is_multiple_of(8) || !syncd.is_multiple_of(8) {
                st.bad_headers += 1;
                self.resync();
                continue;
            }
            let data = &cw[80..80 + dfl];
            let mut start = 0usize;
            match self.pkt_pos {
                Some(p) if (188 - p) % 188 * 8 == syncd => {}
                _ => {
                    // align on the first packet of this data field
                    self.pkt.clear();
                    self.have_prev = false;
                    if syncd >= dfl {
                        self.pkt_pos = None;
                        continue;
                    }
                    start = syncd / 8;
                    self.pkt_pos = Some(0);
                }
            }
            for i in start..dfl / 8 {
                let byte = bits_to(&data[i * 8..i * 8 + 8]) as u8;
                let p = self.pkt_pos.unwrap_or(0);
                if p == 0 {
                    // the CRC-8 of the packet before, in place of this packet's sync byte
                    let bad = self.have_prev && byte != self.crc;
                    if bad {
                        st.crc_errors += 1;
                    }
                    self.release(ts, bad);
                    self.pkt.clear();
                    self.pkt.push(0x47);
                    self.crc = 0;
                } else {
                    self.pkt.push(byte);
                    self.crc = self.crc_tab[(self.crc ^ byte) as usize];
                }
                let np = (p + 1) % 188;
                self.pkt_pos = Some(np);
                if np == 0 && self.pkt.len() == 188 {
                    self.release(ts, false);
                    self.held = Some(self.pkt.clone());
                    st.packets += 1;
                    self.have_prev = true;
                }
            }
        }
        if !self.have_prev {
            // the stream broke after it: nothing will check it
            self.release(ts, false);
        }
        st
    }

    /// Whole TS packets a FEC block carries (the most a lost block can take with it).
    pub fn packets_per_block(&self) -> u64 {
        ((self.fec.k_bch() - 80) / 1504) as u64
    }

    /// Sends the held packet, with the transport error indicator set when `bad`.
    fn release(&mut self, ts: &mut Vec<u8>, bad: bool) {
        if let Some(mut p) = self.held.take() {
            if bad {
                p[1] |= 0x80;
            }
            ts.extend_from_slice(&p);
        }
    }
}

fn bits_to(b: &[u8]) -> u32 {
    b.iter().fold(0u32, |v, &x| (v << 1) | x as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gen::{default_cfg, Generator};
    use crate::l1::L1Decoder;

    pub(crate) fn test_ts(n: usize, seed: u32) -> Vec<u8> {
        let mut s = seed;
        let mut out = Vec::with_capacity(n * 188);
        for i in 0..n {
            out.push(0x47);
            out.push(0x01);
            out.push(0x00);
            out.push(0x10 | (i as u8 & 15));
            for _ in 4..188 {
                s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                out.push((s >> 24) as u8);
            }
        }
        out
    }

    fn roundtrip(cfg: &Cfg, frames: usize) {
        let mut g = Generator::new(cfg).expect("generator");
        let mut be = BackEnd::new(cfg).expect("back end");
        let mut l1 = L1Decoder::new();
        let fb = g.frame_bytes();
        let ts = test_ts(fb * frames / 188 + 2, 3);
        let mut out = Vec::new();
        for fi in 0..frames {
            let cells = g.frame_cells(&ts[fi * fb..(fi + 1) * fb]);
            let n0 = vec![0.01f32; cells.len()];
            // L1 from the P2 cells
            let mut p2 = Vec::new();
            let mut pos = 0;
            for l in 0..N_P2 {
                let n = be.frame.symbol_size(l);
                p2.extend_from_slice(&cells[pos..pos + n]);
                pos += n;
            }
            let (c, info) = l1.decode(&p2, &n0[..p2.len()]).expect("L1");
            assert_eq!(&c, cfg);
            assert_eq!(info.frame_idx, fi % cfg.num_t2_frames);
            let st = be.decode_frame(&cells, &n0, &mut out);
            assert_eq!(st.bad_blocks, 0);
            assert_eq!(st.crc_errors, 0);
        }
        assert!(out.len() > 188);
        // the stream starts at the first packet boundary the first BB frame announces (0 here)
        assert_eq!(&out[..], &ts[..out.len()]);
    }

    #[test]
    fn roundtrip_modes() {
        for (m, r, gi, rot, ti) in [
            (0u8, 2u8, 2u8, false, 0usize),
            (1, 2, 2, false, 0),
            (2, 3, 0, false, 0),
            (3, 0, 1, false, 0),
            (1, 1, 3, true, 0),
            (0, 4, 2, false, 3),
            (2, 5, 2, true, 2),
        ] {
            let mut c = default_cfg(m, r, gi, 20);
            c.plp_rotation = rot;
            if ti > 0 {
                c.ti_blocks = ti.min(c.fec_blocks);
            }
            roundtrip(&c, 3);
        }
    }

    #[test]
    fn packet_with_bad_crc_gets_tei() {
        let mut b = BackEnd::new(&default_cfg(1, 2, 2, 20)).expect("backend");
        let mut ts = Vec::new();
        let mut pkt = vec![0u8; 188];
        pkt[0] = 0x47;
        b.held = Some(pkt.clone());
        b.release(&mut ts, true);
        assert_eq!(ts[1] & 0x80, 0x80);
        b.held = Some(pkt);
        b.release(&mut ts, false);
        assert_eq!(ts[188 + 1] & 0x80, 0);
        assert!(b.held.is_none());
    }

    #[test]
    fn roundtrip_lite() {
        for r in [6u8, 7] {
            let mut c = default_cfg(1, r, 2, 24);
            c.lite = true;
            c.fec_blocks = Frame::max_fec_blocks(&c);
            roundtrip(&c, 2);
        }
    }

    #[test]
    fn roundtrip_l1_mods() {
        for l1 in 0..4u8 {
            let mut c = default_cfg(1, 2, 2, 20);
            c.l1_mod = l1;
            c.fec_blocks = Frame::max_fec_blocks(&c);
            roundtrip(&c, 2);
        }
    }
}
