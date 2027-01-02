// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2027 cpicoto

//! Makes transport streams with Codec 2 voice for the tests, as the firmware is to send them. It
//! does not encode: the codec frames are given.

use datv_ts::crc32_mpeg2;

use crate::{Mode, Unit};

pub const PMT_PID: u16 = 0x640;
pub const PCR_PID: u16 = 0x641;
pub const VOICE_PID: u16 = 0x642;

/// One transmission.
pub struct Transmission<'a> {
    /// The C library's number of the mode.
    pub mode: u8,
    /// Codec frames as c2enc writes them: each filled up to whole bytes.
    pub frames: &'a [u8],
    pub callsign: &'a str,
    pub test_station: bool,
    /// Time stamp of the first sample, 90 kHz.
    pub pts: u64,
}

impl Transmission<'_> {
    /// The audio units with their time stamps.
    ///
    /// # Panics
    /// If there is no decoder for the mode.
    pub fn units(&self) -> Vec<(u64, Vec<u8>)> {
        let mode = Mode::from_number(self.mode).expect("a mode");
        let bits = mode.frame_bits();
        let bytes = bits.div_ceil(8);
        let full = (Unit::BYTES - 14) * 8 / bits;
        let count = self.frames.len() / bytes;
        let call = self.callsign.bytes().rev().fold(0u64, |n, c| {
            let digit = match c {
                b'A'..=b'Z' => c - b'A' + 1,
                b'0'..=b'9' => c - b'0' + 27,
                b'-' => 37,
                b'/' => 38,
                b'.' => 39,
                _ => 0,
            };
            n * 40 + u64::from(digit)
        });
        self.frames
            .chunks(full * bytes)
            .enumerate()
            .map(|(i, chunk)| {
                let first = i * full;
                let n = chunk.len() / bytes;
                let last = first + n == count;
                let flags = 1 | u8::from(last) << 1 | u8::from(self.test_station) << 2;
                let mut u = vec![0x10 | flags, self.mode, n as u8, 0];
                u.extend_from_slice(&(first as u32).to_be_bytes());
                u.extend_from_slice(&call.to_be_bytes()[2..]);
                u.resize(Unit::BYTES, 0);
                for (k, f) in chunk.chunks_exact(bytes).enumerate() {
                    for b in 0..bits {
                        let at = k * bits + b;
                        u[14 + at / 8] |= (f[b / 8] >> (7 - b % 8) & 1) << (7 - at % 8);
                    }
                }
                let ticks = first * mode.frame_samples() * 90 / 8;
                ((self.pts + ticks as u64) & 0x1_FFFF_FFFF, u)
            })
            .collect()
    }

    /// The transport stream: before each unit the tables and a clock reference, behind it
    /// `nulls` null packets.
    pub fn stream(&self, nulls: usize) -> Vec<u8> {
        let mut out = Vec::new();
        for (i, (pts, u)) in self.units().into_iter().enumerate() {
            let counter = i as u8 & 15;
            out.extend(table(0, counter, &pat()));
            out.extend(table(PMT_PID, counter, &pmt(true)));
            out.extend(clock(pts.wrapping_sub(45_000) & 0x1_FFFF_FFFF));
            out.extend(voice(pts, counter, &u));
            for _ in 0..nulls {
                let mut p = [0xFF; 188];
                p[..4].copy_from_slice(&[0x47, 0x1F, 0xFF, 0x10]);
                out.extend(p);
            }
        }
        out
    }
}

/// A packet with one audio unit.
pub fn voice(pts: u64, counter: u8, unit: &[u8]) -> [u8; 188] {
    let mut p = [0; 188];
    p[..4].copy_from_slice(&header(VOICE_PID, 0x40, 0x10 | counter));
    p[4..13].copy_from_slice(&[0, 0, 1, 0xBD, 0, 178, 0x84, 0x80, 5]);
    p[13] = 0x21 | (pts >> 29) as u8 & 0x0E;
    p[14] = (pts >> 22) as u8;
    p[15] = 1 | (pts >> 14) as u8 & 0xFE;
    p[16] = (pts >> 7) as u8;
    p[17] = 1 | (pts << 1) as u8 & 0xFE;
    p[18..].copy_from_slice(unit);
    p
}

pub fn pat() -> Vec<u8> {
    let pid = PMT_PID.to_be_bytes();
    with_crc(vec![
        0,
        0xB0,
        0,
        0,
        1,
        0xC1,
        0,
        0,
        0,
        1,
        0xE0 | pid[0],
        pid[1],
    ])
}

/// With an H.265 stream, and the voice or a private stream of another kind.
pub fn pmt(voice: bool) -> Vec<u8> {
    let (pcr, pid) = (PCR_PID.to_be_bytes(), VOICE_PID.to_be_bytes());
    let mut s = vec![2, 0xB0, 0, 0, 1, 0xC1, 0, 0, 0xE0 | pcr[0], pcr[1], 0xF0, 0];
    s.extend([0x24, 0xE0 | pcr[0], pcr[1], 0xF0, 0]);
    s.extend([0x06, 0xE0 | pid[0], pid[1], 0xF0, 6, 5, 4]);
    s.extend(if voice { b"WC2A" } else { b"KLVA" });
    with_crc(s)
}

/// A packet that holds the whole section.
pub fn table(pid: u16, counter: u8, s: &[u8]) -> [u8; 188] {
    let mut p = [0xFF; 188];
    p[..4].copy_from_slice(&header(pid, 0x40, 0x10 | counter));
    p[4] = 0;
    p[5..5 + s.len()].copy_from_slice(s);
    p
}

fn clock(base: u64) -> [u8; 188] {
    let mut p = [0xFF; 188];
    p[..4].copy_from_slice(&header(PCR_PID, 0, 0x20));
    p[4..6].copy_from_slice(&[183, 0x10]);
    p[6..12].copy_from_slice(&(base << 15 | 0x3F << 9).to_be_bytes()[2..]);
    p
}

fn header(pid: u16, flags: u8, last: u8) -> [u8; 4] {
    [0x47, flags | (pid >> 8) as u8, pid as u8, last]
}

fn with_crc(mut s: Vec<u8>) -> Vec<u8> {
    s[2] = (s.len() + 4 - 3) as u8;
    let crc = crc32_mpeg2(&s);
    s.extend(crc.to_be_bytes());
    s
}
