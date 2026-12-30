// SPDX-License-Identifier: GPL-3.0-or-later
//! Small synthetic MPEG-TS generator (adapted from the datv-ts tests). Shared by the unit tests
//! (via `#[path]`) and the integration tests.
#![allow(dead_code)]

use std::collections::HashMap;

pub const TS: usize = 188;
pub const PMT_PID: u16 = 0x1000;
pub const VIDEO_PID: u16 = 0x0100;
pub const AUDIO_PID: u16 = 0x0101;

fn with_crc(mut s: Vec<u8>) -> Vec<u8> {
    let crc = datv_ts::crc32_mpeg2(&s);
    s.extend_from_slice(&crc.to_be_bytes());
    s
}

fn section(table_id: u8, syntax_bits: u8, body: &[u8]) -> Vec<u8> {
    let len = body.len() + 4;
    let mut s = vec![table_id, syntax_bits | ((len >> 8) as u8 & 0x0F), len as u8];
    s.extend_from_slice(body);
    with_crc(s)
}

pub fn pat_section(ts_id: u16, version: u8, programs: &[(u16, u16)]) -> Vec<u8> {
    let mut b = ts_id.to_be_bytes().to_vec();
    b.extend_from_slice(&[0xC1 | (version << 1), 0x00, 0x00]);
    for &(program, pid) in programs {
        b.extend_from_slice(&program.to_be_bytes());
        b.extend_from_slice(&[0xE0 | (pid >> 8) as u8, pid as u8]);
    }
    section(0x00, 0xB0, &b)
}

pub fn pmt_section(program: u16, pcr: u16, streams: &[(u8, u16)]) -> Vec<u8> {
    let mut b = program.to_be_bytes().to_vec();
    b.extend_from_slice(&[
        0xC1,
        0x00,
        0x00,
        0xE0 | (pcr >> 8) as u8,
        pcr as u8,
        0xF0,
        0x00,
    ]);
    for &(stream_type, pid) in streams {
        b.extend_from_slice(&[stream_type, 0xE0 | (pid >> 8) as u8, pid as u8, 0xF0, 0x00]);
    }
    section(0x02, 0xB0, &b)
}

/// SDT actual with one service descriptor per (service_id, provider, name).
pub fn sdt_section(ts_id: u16, services: &[(u16, &str, &str)]) -> Vec<u8> {
    let mut b = ts_id.to_be_bytes().to_vec();
    b.extend_from_slice(&[0xC1, 0x00, 0x00, 0xFF, 0x01, 0xFF]);
    for &(sid, provider, name) in services {
        let (provider, name) = (provider.as_bytes(), name.as_bytes());
        let mut d = vec![0x48, (3 + provider.len() + name.len()) as u8, 0x01];
        d.push(provider.len() as u8);
        d.extend_from_slice(provider);
        d.push(name.len() as u8);
        d.extend_from_slice(name);
        b.extend_from_slice(&sid.to_be_bytes());
        b.extend_from_slice(&[0xFC, 0x80 | (d.len() >> 8) as u8, d.len() as u8]);
        b.extend_from_slice(&d);
    }
    section(0x42, 0xF0, &b)
}

#[derive(Default)]
pub struct TsGen {
    cc: HashMap<u16, u8>,
    seq: u32,
}

/// (service_id, pmt_pid, video_pid, name)
pub type Program = (u16, u16, u16, &'static str);

impl TsGen {
    pub fn packet(&mut self, pid: u16, pusi: bool, payload: &[u8]) -> Vec<u8> {
        assert!(payload.len() <= 184);
        let cc = self.cc.entry(pid).or_insert(0);
        let mut p = vec![
            0x47,
            (u8::from(pusi) << 6) | (pid >> 8) as u8,
            pid as u8,
            0x10 | (*cc & 0x0F),
        ];
        *cc = cc.wrapping_add(1);
        p.extend_from_slice(payload);
        p.resize(TS, 0xFF);
        p
    }

    pub fn null(&mut self) -> Vec<u8> {
        let mut p = vec![0x47, 0x1F, 0xFF, 0x10];
        p.resize(TS, 0xFF);
        p
    }

    /// Payload packet with a running sequence number in bytes 4..8 (makes every packet unique).
    pub fn pes(&mut self, pid: u16) -> Vec<u8> {
        self.seq = self.seq.wrapping_add(1);
        let mut payload = self.seq.to_be_bytes().to_vec();
        payload.resize(184, 0xAA);
        self.packet(pid, false, &payload)
    }

    pub fn psi(&mut self, pid: u16, section: &[u8]) -> Vec<u8> {
        let mut data = vec![0x00];
        data.extend_from_slice(section);
        let mut out = Vec::new();
        for (i, chunk) in data.chunks(184).enumerate() {
            out.extend(self.packet(pid, i == 0, chunk));
        }
        out
    }

    /// PAT + PMT + SDT for one station, then `video` video packets and one null packet.
    pub fn station(&mut self, name: &str, video: usize) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(self.psi(0, &pat_section(1, 0, &[(1, PMT_PID)])));
        out.extend(self.psi(
            PMT_PID,
            &pmt_section(1, VIDEO_PID, &[(0x1B, VIDEO_PID), (0x0F, AUDIO_PID)]),
        ));
        out.extend(self.psi(0x11, &sdt_section(1, &[(1, "N0CALL-TX", name)])));
        for _ in 0..video {
            out.extend(self.pes(VIDEO_PID));
        }
        out.extend(self.null());
        out
    }

    /// Multi-program PSI + `video` packets per program.
    pub fn multi(&mut self, programs: &[Program], video: usize) -> Vec<u8> {
        let mut out = Vec::new();
        let pat: Vec<(u16, u16)> = programs.iter().map(|p| (p.0, p.1)).collect();
        out.extend(self.psi(0, &pat_section(7, 1, &pat)));
        for &(sid, pmt, vid, _) in programs {
            out.extend(self.psi(pmt, &pmt_section(sid, vid, &[(0x1B, vid)])));
        }
        let sdt: Vec<(u16, &str, &str)> = programs.iter().map(|p| (p.0, "REP", p.3)).collect();
        out.extend(self.psi(0x11, &sdt_section(7, &sdt)));
        for _ in 0..video {
            for &(_, _, vid, _) in programs {
                out.extend(self.pes(vid));
            }
        }
        out
    }
}

pub fn pid_of(p: &[u8]) -> u16 {
    (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2])
}
