// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! MPEG transport stream of one programme at a constant rate, on the clock of the radio's samples.

use std::collections::VecDeque;

use datv_ts::crc32_mpeg2;

const PMT: u16 = 0x20;
const VIDEO: u16 = 0x100;
const AUDIO: u16 = 0x101;
const PACKET_BITS: f64 = 188.0 * 8.0;
/// Seconds between clock references, and between tables.
const PCR_EVERY: f64 = 0.02;
const TABLES_EVERY: f64 = 0.1;

#[derive(Default)]
pub(crate) struct Mux {
    rate: f64,
    /// Seconds of the stream sent, `None` while it stands still.
    now: Option<f64>,
    video: VecDeque<[u8; 188]>,
    audio: VecDeque<[u8; 188]>,
    tables: VecDeque<[u8; 188]>,
    next_pcr: f64,
    next_tables: f64,
    /// Continuity counters: tables (PAT, PMT, SDT), video, audio.
    counters: [u8; 5],
}

impl Mux {
    /// `rate` in bit/s, with everything.
    pub(crate) fn new(rate: f64) -> Self {
        Self {
            rate,
            ..Self::default()
        }
    }

    pub(crate) fn running(&self) -> bool {
        self.now.is_some()
    }

    /// Starts the stream at `t` seconds.
    pub(crate) fn start(&mut self, t: f64) {
        self.now = Some(t);
        self.next_pcr = t;
        self.next_tables = t;
    }

    /// Stops it, and forgets what was not sent.
    pub(crate) fn stop(&mut self) {
        self.now = None;
        self.video.clear();
        self.audio.clear();
        self.tables.clear();
    }

    /// Bits of video waiting.
    pub(crate) fn backlog(&self) -> usize {
        self.video.len() * 188 * 8
    }

    /// A coded picture, to be shown at `pts` seconds.
    pub(crate) fn picture(&mut self, pts: f64, data: &[u8]) {
        let pes = pes(0xE0, pts, data, false);
        packets(VIDEO, &pes, &mut self.video);
    }

    pub(crate) fn sound(&mut self, pts: f64, data: &[u8]) {
        let pes = pes(0xC0, pts, data, true);
        packets(AUDIO, &pes, &mut self.audio);
    }

    /// Appends the packets due until `t` seconds to `out`.
    pub(crate) fn send(&mut self, t: f64, out: &mut Vec<u8>) {
        let Some(mut now) = self.now else { return };
        let step = PACKET_BITS / self.rate;
        while now + step <= t {
            let p = self.next(now);
            out.extend_from_slice(&p);
            now += step;
        }
        self.now = Some(now);
    }

    /// Appends what still waits, at the stream's rate.
    pub(crate) fn finish(&mut self, out: &mut Vec<u8>) {
        while let (Some(now), false) = (self.now, self.video.is_empty() && self.audio.is_empty()) {
            self.send(now + 1.5 * PACKET_BITS / self.rate, out);
        }
    }

    fn next(&mut self, now: f64) -> [u8; 188] {
        if now >= self.next_pcr {
            self.next_pcr = now + PCR_EVERY;
            return pcr(now, self.counters[3].wrapping_sub(1) & 15);
        }
        if now >= self.next_tables {
            self.next_tables = now + TABLES_EVERY;
            for (pid, s) in [(0, pat()), (PMT, pmt()), (0x11, sdt())] {
                self.tables.push_back(section(pid, &s));
            }
        }
        let queued = self
            .tables
            .pop_front()
            .or_else(|| self.audio.pop_front())
            .or_else(|| self.video.pop_front());
        let Some(mut p) = queued else {
            let mut p = [0xFF; 188];
            p[..4].copy_from_slice(&[0x47, 0x1F, 0xFF, 0x10]);
            return p;
        };
        let counter = match u16::from(p[1] & 0x1F) << 8 | u16::from(p[2]) {
            0 => 0,
            PMT => 1,
            0x11 => 2,
            VIDEO => 3,
            _ => 4,
        };
        let counter = &mut self.counters[counter];
        p[3] |= *counter;
        *counter = (*counter + 1) & 15;
        p
    }
}

/// The counter is filled in when the packet is sent.
fn header(pid: u16, start: bool, control: u8) -> [u8; 4] {
    let start = if start { 0x40 } else { 0 };
    [0x47, start | (pid >> 8) as u8, pid as u8, control << 4]
}

/// A packet with a clock reference only. It repeats the counter of the last packet with data.
fn pcr(now: f64, counter: u8) -> [u8; 188] {
    let mut p = [0xFF; 188];
    p[..4].copy_from_slice(&header(VIDEO, false, 2));
    p[3] |= counter;
    p[4] = 183;
    p[5] = 0x10;
    let ticks = (now * 27e6).round() as u64;
    let (base, ext) = ((ticks / 300) & 0x1_FFFF_FFFF, ticks % 300);
    let v = base << 15 | 0x3F << 9 | ext;
    p[6..12].copy_from_slice(&v.to_be_bytes()[2..]);
    p
}

/// A PES packet with a presentation time.
fn pes(id: u8, pts: f64, data: &[u8], with_length: bool) -> Vec<u8> {
    let t = (pts * 90e3).round() as u64 & 0x1_FFFF_FFFF;
    // the length may be left open for video
    let length = if with_length { data.len() + 8 } else { 0 } as u16;
    let mut v = Vec::with_capacity(data.len() + 14);
    v.extend_from_slice(&[0, 0, 1, id]);
    v.extend_from_slice(&length.to_be_bytes());
    v.extend_from_slice(&[
        0x84, // data aligned
        0x80,
        5,
        0x21 | (t >> 29) as u8 & 0x0E,
        (t >> 22) as u8,
        0x01 | (t >> 14) as u8 & 0xFE,
        (t >> 7) as u8,
        0x01 | (t << 1) as u8 & 0xFE,
    ]);
    v.extend_from_slice(data);
    v
}

/// Transport packets on `pid` with a piece of sound to be heard at `pts` seconds. Their continuity
/// counters are 0: whoever sends them fills them in.
pub fn sound_packets(pid: u16, pts: f64, data: &[u8]) -> VecDeque<[u8; 188]> {
    let mut out = VecDeque::new();
    packets(pid, &pes(0xC0, pts, data, true), &mut out);
    out
}

/// Cuts a PES packet into transport packets; the first says that decoding can start here, the
/// last is filled up in front of its data.
fn packets(pid: u16, pes: &[u8], out: &mut VecDeque<[u8; 188]>) {
    let mut rest = pes;
    let mut first = true;
    while !rest.is_empty() {
        let mut p = [0xFF; 188];
        let n = rest.len().min(if first { 182 } else { 184 });
        let fill = 184 - n;
        p[..4].copy_from_slice(&header(pid, first, if fill > 0 { 3 } else { 1 }));
        if fill > 0 {
            p[4] = fill as u8 - 1;
        }
        if fill > 1 {
            p[5] = if first { 0x40 } else { 0 };
        }
        p[4 + fill..].copy_from_slice(&rest[..n]);
        rest = &rest[n..];
        first = false;
        out.push_back(p);
    }
}

fn section(pid: u16, s: &[u8]) -> [u8; 188] {
    let mut p = [0xFF; 188];
    p[..4].copy_from_slice(&header(pid, true, 1));
    p[4] = 0;
    p[5..5 + s.len()].copy_from_slice(s);
    p
}

/// A section from what follows its length field.
fn with_crc(table: u8, body: &[u8]) -> Vec<u8> {
    let n = body.len() as u16 + 4;
    // the bit after the syntax indicator is 0 in MPEG's own tables and 1 in DVB's
    let flags = if table < 0x40 { 0xB0 } else { 0xF0 };
    let mut s = vec![table, flags | (n >> 8) as u8, n as u8];
    s.extend_from_slice(body);
    s.extend_from_slice(&crc32_mpeg2(&s).to_be_bytes());
    s
}

fn pat() -> Vec<u8> {
    with_crc(
        0x00,
        &[0, 1, 0xC1, 0, 0, 0, 1, 0xE0 | (PMT >> 8) as u8, PMT as u8],
    )
}

fn pmt() -> Vec<u8> {
    let pid = |p: u16| [0xE0 | (p >> 8) as u8, p as u8];
    let (v, a) = (pid(VIDEO), pid(AUDIO));
    with_crc(
        0x02,
        &[
            0, 1, 0xC1, 0, 0, v[0], v[1], 0xF0, 0, // clock with the video
            0x02, v[0], v[1], 0xF0, 0, // MPEG-2 video
            0x03, a[0], a[1], 0xF0, 0, // MPEG-1 audio
        ],
    )
}

fn sdt() -> Vec<u8> {
    let (provider, name) = (b"datvtools", b"FM-ATV");
    let mut d = vec![0x01, provider.len() as u8]; // digital television
    d.extend_from_slice(provider);
    d.push(name.len() as u8);
    d.extend_from_slice(name);
    // stream 1 of network 0xFF00; one service, running, not scrambled
    let mut b = vec![0, 1, 0xC1, 0, 0, 0xFF, 0, 0xFF, 0, 1, 0xFC, 0x80];
    b.push(d.len() as u8 + 2);
    b.extend_from_slice(&[0x48, d.len() as u8]);
    b.extend_from_slice(&d);
    with_crc(0x42, &b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn section_headers() {
        for (s, table, flags) in [(pat(), 0, 0xB0), (pmt(), 2, 0xB0), (sdt(), 0x42, 0xF0)] {
            assert_eq!((s[0], s[1]), (table, flags));
            assert_eq!(usize::from(s[2]) + 3, s.len());
            assert_eq!(crc32_mpeg2(&s), 0);
        }
    }
}
