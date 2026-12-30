// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! MPEG-2 video encoder (ISO/IEC 13818-2, Main Profile at Main Level) for interlaced SD pictures.
//!
//! Every picture is an I picture: received noise does not predict well, a player can start at any
//! picture, and a lost packet spoils only one. Macroblocks use the field DCT where the two fields
//! differ.

use crate::mp2::BitWriter;
use crate::video::{Frame, System, WIDTH};

/// Bits of a buffer (vbv_buffer_size) at Main Level.
const VBV_16K: u32 = 112;
const COLUMNS: usize = WIDTH / 16;

/// The default intra matrix, in raster order.
#[rustfmt::skip]
const MATRIX: [u16; 64] = [
     8, 16, 19, 22, 26, 27, 29, 34,
    16, 16, 22, 24, 27, 29, 34, 37,
    19, 22, 26, 27, 29, 34, 34, 38,
    22, 22, 26, 27, 29, 34, 37, 40,
    22, 26, 27, 29, 32, 35, 40, 48,
    26, 27, 29, 32, 35, 40, 48, 58,
    26, 27, 29, 34, 38, 46, 56, 69,
    27, 29, 35, 38, 46, 56, 69, 83,
];

#[rustfmt::skip]
pub(crate) const ZIGZAG: [usize; 64] = [
     0,  1,  8, 16,  9,  2,  3, 10, 17, 24, 32, 25, 18, 11,  4,  5,
    12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13,  6,  7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// Coefficient codes without the sign (table B.14), by run and level from 1: (code, bits).
#[rustfmt::skip]
const RUNS: [&[(u16, u8)]; 32] = [
    &[(0x3, 2), (0x4, 4), (0x5, 5), (0x6, 7), (0x26, 8), (0x21, 8), (0xa, 10), (0x1d, 12),
      (0x18, 12), (0x13, 12), (0x10, 12), (0x1a, 13), (0x19, 13), (0x18, 13), (0x17, 13), (0x1f, 14),
      (0x1e, 14), (0x1d, 14), (0x1c, 14), (0x1b, 14), (0x1a, 14), (0x19, 14), (0x18, 14), (0x17, 14),
      (0x16, 14), (0x15, 14), (0x14, 14), (0x13, 14), (0x12, 14), (0x11, 14), (0x10, 14), (0x18, 15),
      (0x17, 15), (0x16, 15), (0x15, 15), (0x14, 15), (0x13, 15), (0x12, 15), (0x11, 15), (0x10, 15)],
    &[(0x3, 3), (0x6, 6), (0x25, 8), (0xc, 10), (0x1b, 12), (0x16, 13), (0x15, 13), (0x1f, 15),
      (0x1e, 15), (0x1d, 15), (0x1c, 15), (0x1b, 15), (0x1a, 15), (0x19, 15), (0x13, 16), (0x12, 16),
      (0x11, 16), (0x10, 16)],
    &[(0x5, 4), (0x4, 7), (0xb, 10), (0x14, 12), (0x14, 13)],
    &[(0x7, 5), (0x24, 8), (0x1c, 12), (0x13, 13)],
    &[(0x6, 5), (0xf, 10), (0x12, 12)],
    &[(0x7, 6), (0x9, 10), (0x12, 13)],
    &[(0x5, 6), (0x1e, 12), (0x14, 16)],
    &[(0x4, 6), (0x15, 12)],
    &[(0x7, 7), (0x11, 12)],
    &[(0x5, 7), (0x11, 13)],
    &[(0x27, 8), (0x10, 13)],
    &[(0x23, 8), (0x1a, 16)],
    &[(0x22, 8), (0x19, 16)],
    &[(0x20, 8), (0x18, 16)],
    &[(0xe, 10), (0x17, 16)],
    &[(0xd, 10), (0x16, 16)],
    &[(0x8, 10), (0x15, 16)],
    &[(0x1f, 12)], &[(0x1a, 12)], &[(0x19, 12)], &[(0x17, 12)], &[(0x16, 12)],
    &[(0x1f, 13)], &[(0x1e, 13)], &[(0x1d, 13)], &[(0x1c, 13)], &[(0x1b, 13)],
    &[(0x1f, 16)], &[(0x1e, 16)], &[(0x1d, 16)], &[(0x1c, 16)], &[(0x1b, 16)],
];
const END_OF_BLOCK: (u32, u32) = (0b10, 2);
const ESCAPE: (u32, u32) = (0b1, 6);

/// Sizes of the DC difference (tables B.12 and B.13): (code, bits).
#[rustfmt::skip]
const DC_LUMA: [(u32, u32); 12] = [
    (0x4, 3), (0x0, 2), (0x1, 2), (0x5, 3), (0x6, 3), (0xe, 4),
    (0x1e, 5), (0x3e, 6), (0x7e, 7), (0xfe, 8), (0x1fe, 9), (0x1ff, 9),
];
#[rustfmt::skip]
const DC_CHROMA: [(u32, u32); 12] = [
    (0x0, 2), (0x1, 2), (0x2, 2), (0x6, 3), (0xe, 4), (0x1e, 5),
    (0x3e, 6), (0x7e, 7), (0xfe, 8), (0x1fe, 9), (0x3fe, 10), (0x3ff, 10),
];

/// One macroblock: its six blocks after the DCT, in raster order.
struct Block16 {
    field_dct: bool,
    blocks: [[f32; 64]; 6],
}

pub(crate) struct VideoEncoder {
    bit_rate: u32,
    /// The quantiser step the last picture ended up with, 2 to 62.
    quant: f32,
    cosines: [[f32; 8]; 8],
}

impl VideoEncoder {
    pub(crate) fn new(bit_rate: u32) -> Self {
        let mut cosines = [[0.0; 8]; 8];
        for (u, row) in cosines.iter_mut().enumerate() {
            for (x, c) in row.iter_mut().enumerate() {
                let a = if u == 0 { 0.125f64.sqrt() } else { 0.5 };
                let p = (2 * x + 1) as f64 * u as f64 * std::f64::consts::PI / 16.0;
                *c = (a * p.cos()) as f32;
            }
        }
        Self {
            bit_rate,
            quant: 8.0,
            cosines,
        }
    }

    /// Encodes a picture in no more than `limit` bits if the coarsest quantiser allows it.
    pub(crate) fn encode(&mut self, f: &Frame, limit: usize) -> Vec<u8> {
        let mbs = self.transform(f);
        let target = (f64::from(self.bit_rate) / f.system.frame_hz()).min(0.95 * limit as f64);
        // coarser every time, and at last as coarse as it gets from top to bottom
        let mut quant = self.quant;
        loop {
            let coarsest = quant >= 62.0;
            let (out, used) = self.write(f.system, &mbs, quant, target);
            let bits = out.len() * 8;
            if bits <= limit || coarsest {
                let ratio = (bits as f64 / target) as f32;
                self.quant = (used * ratio.powf(0.7)).clamp(2.0, 62.0);
                return out;
            }
            quant = (quant * 1.6).min(62.0);
        }
    }

    fn dct(&self, x: &[f32; 64]) -> [f32; 64] {
        let c = &self.cosines;
        let mut t = [0.0f32; 64];
        // rows, then columns, each as sums and differences of the two ends
        for (x, t) in x.chunks_exact(8).zip(t.chunks_exact_mut(8)) {
            for u in 0..8 {
                let s = if u % 2 == 0 { 1.0 } else { -1.0 };
                t[u] = (0..4).map(|k| c[u][k] * (x[k] + s * x[7 - k])).sum();
            }
        }
        let mut o = [0.0f32; 64];
        for u in 0..8 {
            let s = if u % 2 == 0 { 1.0 } else { -1.0 };
            for k in 0..4 {
                for j in 0..8 {
                    o[u * 8 + j] += c[u][k] * (t[k * 8 + j] + s * t[(7 - k) * 8 + j]);
                }
            }
        }
        o
    }

    fn transform(&self, f: &Frame) -> Vec<Block16> {
        let rows = f.system.height() / 16;
        let mut out = Vec::with_capacity(rows * COLUMNS);
        for row in 0..rows {
            for column in 0..COLUMNS {
                let at = |line: usize| &f.y[(row * 16 + line) * WIDTH + column * 16..][..16];
                let differ = |a: usize, b: usize| -> u32 {
                    at(a)
                        .iter()
                        .zip(at(b))
                        .map(|(a, b)| u32::from(a.abs_diff(*b)).pow(2))
                        .sum()
                };
                // neighbours in the picture against neighbours in the field
                let frame: u32 = (0..15).map(|l| differ(l, l + 1)).sum();
                let field: u32 = (0..14).map(|l| differ(l, l + 2)).sum();
                let field_dct = u64::from(field) * 15 < u64::from(frame) * 14;
                let line = |half: usize, l: usize| {
                    if field_dct {
                        half + 2 * l
                    } else {
                        8 * half + l
                    }
                };
                let mut blocks = [[0.0f32; 64]; 6];
                for (b, o) in blocks[..4].iter_mut().enumerate() {
                    let mut x = [0.0f32; 64];
                    for (l, x) in x.chunks_exact_mut(8).enumerate() {
                        let from = &at(line(b / 2, l))[8 * (b % 2)..][..8];
                        x.iter_mut().zip(from).for_each(|(x, v)| *x = f32::from(*v));
                    }
                    *o = self.dct(&x);
                }
                for (o, plane) in blocks[4..].iter_mut().zip([&f.cb, &f.cr]) {
                    let mut x = [0.0f32; 64];
                    for (l, x) in x.chunks_exact_mut(8).enumerate() {
                        let from = &plane[(row * 8 + l) * (WIDTH / 2) + column * 8..][..8];
                        x.iter_mut().zip(from).for_each(|(x, v)| *x = f32::from(*v));
                    }
                    *o = self.dct(&x);
                }
                out.push(Block16 { field_dct, blocks });
            }
        }
        out
    }

    /// The coded picture and the mean quantiser step it took.
    fn write(&self, sys: System, mbs: &[Block16], start: f32, target: f64) -> (Vec<u8>, f32) {
        let mut w = BitWriter::default();
        self.headers(sys, &mut w);
        let rows = sys.height() / 16;
        let mut sum = 0.0;
        let mut quant = start;
        for (row, line) in mbs.chunks_exact(COLUMNS).enumerate() {
            // lean against the bits spent so far, but not hard: half as many again as wanted
            // by the end of the picture makes it 60 % coarser
            if row > 0 && start < 62.0 {
                let over = (w.bits() as f64 - target * row as f64 / rows as f64) / target;
                quant = start * (1.0 + 1.2 * over as f32).clamp(0.5, 3.0);
            }
            let code = (quant / 2.0).round().clamp(1.0, 31.0);
            sum += 2.0 * code;
            slice(&mut w, row, line, code as u32);
        }
        (w.finish(), sum / rows as f32)
    }

    fn headers(&self, sys: System, w: &mut BitWriter) {
        let start = |w: &mut BitWriter, code: u32| w.put(0x100 | code, 32);
        // sequence header: size, 4:3, picture rate, bit rate in 400 bit/s, buffer
        start(w, 0xB3);
        w.put(WIDTH as u32, 12);
        w.put(sys.height() as u32, 12);
        w.put(2, 4);
        w.put(if sys == System::Ntsc { 4 } else { 3 }, 4);
        w.put(self.bit_rate.div_ceil(400), 18);
        w.put(1, 1);
        w.put(VBV_16K, 10);
        w.put(0, 3);
        // sequence extension: Main Profile at Main Level, interlaced, 4:2:0, low delay
        start(w, 0xB5);
        w.put(1, 4);
        w.put(0x48, 8);
        w.put(0, 1);
        w.put(1, 2);
        w.put(0, 4 + 12);
        w.put(1, 1);
        w.put(0, 8);
        w.put(1, 1);
        w.put(0, 7);
        w.align();
        // group of this one picture; no time code
        start(w, 0xB8);
        w.put(1 << 12, 25);
        w.put(0b10, 2);
        w.align();
        // picture header: I picture, no buffer delay given
        start(w, 0x00);
        w.put(0, 10);
        w.put(1, 3);
        w.put(0xFFFF, 16);
        w.put(0, 1);
        w.align();
        // picture coding extension: 10-bit DC, a frame of two fields, top one first
        start(w, 0xB5);
        w.put(8, 4);
        w.put(0xFFFF, 16);
        w.put(2, 2);
        w.put(3, 2);
        w.put(0b10_0000_0000, 10);
        w.align();
    }
}

/// A row of macroblocks with one quantiser.
fn slice(w: &mut BitWriter, row: usize, mbs: &[Block16], code: u32) {
    w.align();
    w.put(0x101 + row as u32, 32);
    w.put(code, 5);
    w.put(0, 1);
    // 16 / (matrix * step), with step = 2 * code
    let scale: [f32; 64] =
        std::array::from_fn(|i| 8.0 / (f32::from(MATRIX[ZIGZAG[i]]) * code as f32));
    let mut dc = [512i32; 3];
    for mb in mbs {
        // next macroblock, intra
        w.put(0b11, 2);
        w.put(u32::from(mb.field_dct), 1);
        for (k, b) in mb.blocks.iter().enumerate() {
            let plane = k.saturating_sub(3);
            block(w, b, &scale, &mut dc[plane], plane > 0);
        }
    }
    w.align();
}

fn block(w: &mut BitWriter, x: &[f32; 64], scale: &[f32; 64], last: &mut i32, chroma: bool) {
    // 10-bit DC: 8 x mean over 2
    let dc = (x[0] / 2.0).round().clamp(0.0, 1023.0) as i32;
    let diff = dc - *last;
    *last = dc;
    let size = 32 - diff.unsigned_abs().leading_zeros();
    let (code, bits) = if chroma { DC_CHROMA } else { DC_LUMA }[size as usize];
    w.put(code, bits);
    if size > 0 {
        let v = if diff < 0 {
            diff + (1 << size) - 1
        } else {
            diff
        };
        w.put(v as u32, size);
    }
    let mut run = 0usize;
    for i in 1..64 {
        let v = x[ZIGZAG[i]] * scale[i];
        // rounding down a little more than up saves bits where there is only noise
        let level = ((v.abs() + 0.42) as u32).min(2047);
        if level == 0 {
            run += 1;
            continue;
        }
        let negative = u32::from(v < 0.0);
        match RUNS.get(run).and_then(|r| r.get(level as usize - 1)) {
            Some(&(code, bits)) => w.put(u32::from(code) << 1 | negative, u32::from(bits) + 1),
            None => {
                w.put(ESCAPE.0, ESCAPE.1);
                w.put(run as u32, 6);
                let v = level as i32;
                w.put((if negative == 1 { -v } else { v }) as u32, 12);
            }
        }
        run = 0;
    }
    w.put(END_OF_BLOCK.0, END_OF_BLOCK.1);
}

/// A decoder for exactly what the encoder writes, for tests.
#[cfg(test)]
pub(crate) mod decode {
    use super::*;

    struct Bits<'a>(&'a [u8], usize);

    impl Bits<'_> {
        fn peek(&self, n: usize) -> u32 {
            (0..n).fold(0, |v, k| {
                let p = self.1 + k;
                let b = self.0.get(p / 8).map_or(0, |b| b >> (7 - p % 8) & 1);
                v << 1 | u32::from(b)
            })
        }
        fn get(&mut self, n: usize) -> u32 {
            let v = self.peek(n);
            self.1 += n;
            v
        }
    }

    fn read_block(b: &mut Bits<'_>, code: u32, last: &mut i32, chroma: bool) -> [f32; 64] {
        let sizes = if chroma { DC_CHROMA } else { DC_LUMA };
        let size = (0..12)
            .find(|&s| b.peek(sizes[s].1 as usize) == sizes[s].0)
            .expect("DC size");
        b.get(sizes[size].1 as usize);
        if size > 0 {
            let v = b.get(size) as i32;
            *last += if v >> (size - 1) == 0 {
                v - (1 << size) + 1
            } else {
                v
            };
        }
        let mut c = [0.0f32; 64];
        c[0] = (*last * 2) as f32;
        let mut i = 0;
        loop {
            if b.peek(2) == END_OF_BLOCK.0 {
                b.get(2);
                return c;
            }
            let (run, level) = if b.peek(6) == ESCAPE.0 {
                b.get(6);
                let run = b.get(6) as usize;
                let v = b.get(12) as i32;
                (run, if v >= 2048 { v - 4096 } else { v })
            } else {
                let (run, level, bits) = RUNS
                    .iter()
                    .enumerate()
                    .flat_map(|(r, l)| l.iter().enumerate().map(move |(k, c)| (r, k + 1, c)))
                    .find(|(_, _, c)| b.peek(c.1.into()) == u32::from(c.0))
                    .map(|(r, l, c)| (r, l as i32, c.1))
                    .expect("coefficient");
                b.get(bits.into());
                (run, if b.get(1) == 1 { -level } else { level })
            };
            i += run + 1;
            let at = ZIGZAG[i];
            c[at] = (level * i32::from(MATRIX[at]) * code as i32) as f32 / 8.0;
        }
    }

    /// The luma, Cb and Cr planes of a coded picture.
    pub(crate) fn picture(data: &[u8], sys: System) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let e = VideoEncoder::new(1);
        let h = sys.height();
        let mut y = vec![0u8; WIDTH * h];
        let mut c = [vec![0u8; WIDTH * h / 4], vec![0u8; WIDTH * h / 4]];
        let mut slices = 0;
        for at in 0..data.len() - 4 {
            let row = match data[at..at + 4] {
                [0, 0, 1, r] if (1..=0xAF).contains(&r) => usize::from(r) - 1,
                _ => continue,
            };
            slices += 1;
            let mut b = Bits(data, at * 8 + 32);
            let code = b.get(5);
            assert_eq!(b.get(1), 0);
            let mut dc = [512i32; 3];
            for column in 0..COLUMNS {
                assert_eq!(b.get(2), 0b11);
                let field = b.get(1) == 1;
                for k in 0..6usize {
                    let plane = k.saturating_sub(3);
                    let f = read_block(&mut b, code, &mut dc[plane], plane > 0);
                    for l in 0..8 {
                        for x in 0..8 {
                            let v: f32 = (0..64)
                                .map(|i| f[i] * e.cosines[i / 8][l] * e.cosines[i % 8][x])
                                .sum();
                            let v = v.round().clamp(0.0, 255.0) as u8;
                            if plane > 0 {
                                c[plane - 1][(row * 8 + l) * WIDTH / 2 + column * 8 + x] = v;
                            } else {
                                let line = if field { k / 2 + 2 * l } else { k / 2 * 8 + l };
                                y[(row * 16 + line) * WIDTH + column * 16 + k % 2 * 8 + x] = v;
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(slices, h / 16);
        let [cb, cr] = c;
        (y, cb, cr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_code_starts_with_another() {
        let mut all: Vec<(u32, u32)> = RUNS
            .iter()
            .flat_map(|r| r.iter())
            .map(|&(c, b)| (u32::from(c), u32::from(b)))
            .collect();
        all.extend([END_OF_BLOCK, ESCAPE]);
        assert_eq!(all.len(), 113);
        for set in [&all[..], &DC_LUMA, &DC_CHROMA] {
            for (i, a) in set.iter().enumerate() {
                for b in &set[i + 1..] {
                    let n = a.1.min(b.1);
                    assert_ne!(a.0 >> (a.1 - n), b.0 >> (b.1 - n), "{a:x?} {b:x?}");
                }
            }
        }
    }

    /// A picture with detail, colour and movement between its fields.
    fn picture(system: System) -> Frame {
        let h = system.height();
        let mut rng = crate::gen::Noise::new(7);
        let y = (0..WIDTH * h)
            .map(|i| {
                let (x, l) = ((i % WIDTH) as f64, (i / WIDTH) as f64);
                let moved = x + 8.0 * (l % 2.0);
                let v = 120.0 + 60.0 * (moved * 0.1).sin() + 30.0 * (l * 0.03).cos();
                (v + 3.0 * rng.gauss()) as u8
            })
            .collect();
        let c = |a: f64| {
            (0..WIDTH * h / 4)
                .map(|i| (128.0 + 60.0 * ((i % 360) as f64 * a).sin()) as u8)
                .collect()
        };
        Frame {
            system,
            at: 0.0,
            y,
            cb: c(0.02),
            cr: c(0.03),
        }
    }

    #[test]
    fn a_decoder_gets_the_picture_back() {
        for system in [System::Ntsc, System::Pal] {
            let f = picture(system);
            let mut e = VideoEncoder::new(10_000_000);
            let target = 10e6 / system.frame_hz();
            let mut last = Vec::new();
            for k in 0..8 {
                last = e.encode(&f, 700_000);
                let bits = last.len() as f64 * 8.0;
                assert!(k < 4 || (bits / target - 1.0).abs() < 0.1, "{k}: {bits}");
            }
            let (y, cb, cr) = decode::picture(&last, system);
            for (a, b, limit) in [(&f.y, &y, 36.0), (&f.cb, &cb, 40.0), (&f.cr, &cr, 40.0)] {
                let mse = a
                    .iter()
                    .zip(b)
                    .map(|(a, b)| f64::from(a.abs_diff(*b)).powi(2))
                    .sum::<f64>()
                    / a.len() as f64;
                let psnr = 10.0 * (255.0f64.powi(2) / mse).log10();
                assert!(psnr > limit, "{system:?}: {psnr:.1} dB");
            }
        }
    }

    #[test]
    fn stays_under_the_limit() {
        let mut f = picture(System::Pal);
        let mut rng = crate::gen::Noise::new(9);
        f.y.iter_mut()
            .for_each(|v| *v = (128.0 + 50.0 * rng.gauss()) as u8);
        let mut e = VideoEncoder::new(8_000_000);
        for _ in 0..3 {
            assert!(e.encode(&f, 600_000).len() * 8 <= 600_000);
        }
    }

    /// A limit that no quantiser can meet: it gives up at the coarsest one.
    #[test]
    fn an_impossible_limit_ends() {
        // quiet at the top, busy below: the rows' mean step stays under the coarsest one
        let mut f = picture(System::Pal);
        let mut rng = crate::gen::Noise::new(9);
        let from = f.y.len() / 3;
        f.y[..from].fill(128);
        f.y[from..]
            .iter_mut()
            .for_each(|v| *v = (128.0 + 50.0 * rng.gauss()) as u8);
        let mut e = VideoEncoder::new(8_000_000);
        for _ in 0..3 {
            assert!(e.encode(&f, 20_000).len() * 8 > 20_000);
        }
    }
}
