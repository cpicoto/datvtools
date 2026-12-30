// SPDX-License-Identifier: GPL-3.0-or-later
//! Per-program forwarding: every program of the PAT re-sent as its own single-program TS
//! (port of the I/O half of `SetProgramForward` in `LibreSDR/TsStreamMonitor.cs`).
//!
//! `datv-ts` keeps the program list (PAT order, PMT PIDs, PCR and elementary PIDs); this router
//! takes that list after each datagram and routes the datagram's packets:
//!
//! * a packet goes unchanged to every program that owns its PID (PMT, PCR, elementary streams;
//!   never PID 0, the SDT PID 0x11 or the null PID) — C# `RoutePacket`/`MapPid`, `:646-656`, `:888-907`;
//! * each input PAT packet makes every forwarded program send its own one-packet PAT listing only
//!   itself, with its own continuity counter — C# `:658-666`, `BuildSingleProgramPat` `:857-885`;
//! * the SDT goes unchanged to every program — C# `:667-674`;
//! * output datagrams hold 7 packets, and a partly filled one is sent once it is 20 ms old
//!   (checked when data arrives) — C# `AppendToProgram`/`FlushProgram`, `ProgramFlushMs`;
//! * program `n` (0-based PAT index) goes to `host:(base_port + n)`; a port above 65535 or equal
//!   to a whole-stream output is skipped with a note — C# `AssignProgramForward` `:724-751`.
//!
//! Difference from the C#: the C# updates its PID map packet by packet; here the table is the
//! one `datv-ts` has after the whole datagram (at most 7 packets). Packets of a program that sit
//! in front of the PAT/PMT announcing it in the same datagram are forwarded here and not in the
//! C#. A program keeps its PAT continuity counter while it stays in the PAT.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use datv_ts::{crc32_mpeg2, section_crc_valid, ProgramInfo, SYNC_BYTE, TS_PACKET_SIZE};
use serde::Serialize;

use super::framing::{pid_of, UNIT_SIZE};

const PID_PAT: u16 = 0x0000;
const PID_SDT: u16 = 0x0011;
const PID_NULL: u16 = 0x1FFF;
/// C# `ProgramFlushMs`.
pub const PROGRAM_FLUSH: Duration = Duration::from_millis(20);

/// Where the single-program streams go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProgramForward {
    pub host: IpAddr,
    /// Program `n` of the PAT goes to `base_port + n`.
    pub base_port: u16,
}

/// Per-program output, for the status JSON (C# `TsProgramInfo.ForwardEndpoint/ForwardNote`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProgramOutputStats {
    pub index: usize,
    pub service_id: u16,
    pub pmt_pid: u16,
    /// `ip:port`, empty when not forwarded.
    pub endpoint: String,
    /// Why it is not forwarded (empty when it is).
    pub note: String,
    pub datagrams: u64,
    pub bytes: u64,
    pub send_errors: u64,
}

#[derive(Debug)]
struct ProgramOut {
    index: usize,
    service_id: u16,
    pmt_pid: u16,
    endpoint: Option<SocketAddr>,
    note: String,
    pat_packet: Option<[u8; TS_PACKET_SIZE]>,
    pat_cc: u8,
    out: Vec<u8>,
    out_start: Duration,
    datagrams: u64,
    bytes: u64,
    send_errors: u64,
    send_failure_logged: bool,
}

/// Sends one datagram; errors are counted, never retried.
pub type Send<'a> = dyn FnMut(SocketAddr, &[u8]) -> std::io::Result<()> + 'a;

#[derive(Debug, Default)]
pub struct ProgramRouter {
    forward: Option<ProgramForward>,
    whole_stream: Vec<SocketAddr>,
    programs: Vec<ProgramOut>,
    pid_map: HashMap<u16, Vec<usize>>,
    /// transport_stream_id and `version_number|current_next` byte of the last PAT section 0
    /// (the C# keeps `s[5] & 0x3F`).
    pat_ids: Option<(u16, u8)>,
}

impl ProgramRouter {
    pub fn new(forward: Option<ProgramForward>, whole_stream: Vec<SocketAddr>) -> Self {
        Self {
            forward,
            whole_stream,
            ..Self::default()
        }
    }

    pub fn enabled(&self) -> bool {
        self.forward.is_some()
    }

    pub fn stats(&self) -> Vec<ProgramOutputStats> {
        self.programs
            .iter()
            .map(|g| ProgramOutputStats {
                index: g.index,
                service_id: g.service_id,
                pmt_pid: g.pmt_pid,
                endpoint: g.endpoint.map(|e| e.to_string()).unwrap_or_default(),
                note: g.note.clone(),
                datagrams: g.datagrams,
                bytes: g.bytes,
                send_errors: g.send_errors,
            })
            .collect()
    }

    /// Take the program list `datv-ts` has now (empty after an unlock).
    pub fn sync(&mut self, programs: &[ProgramInfo]) {
        if self.forward.is_none() {
            return;
        }
        let mut old: Vec<Option<ProgramOut>> = std::mem::take(&mut self.programs)
            .into_iter()
            .map(Some)
            .collect();
        let mut list = Vec::with_capacity(programs.len());
        for p in programs {
            let kept = old.iter_mut().find_map(|slot| {
                if slot
                    .as_ref()
                    .is_some_and(|g| g.service_id == p.service_id && g.pmt_pid == p.pmt_pid)
                {
                    slot.take()
                } else {
                    None
                }
            });
            let mut g = kept.unwrap_or_else(|| ProgramOut {
                index: usize::MAX,
                service_id: p.service_id,
                pmt_pid: p.pmt_pid,
                endpoint: None,
                note: String::new(),
                pat_packet: None,
                pat_cc: 0,
                out: Vec::with_capacity(UNIT_SIZE),
                out_start: Duration::ZERO,
                datagrams: 0,
                bytes: 0,
                send_errors: 0,
                send_failure_logged: false,
            });
            let index = list.len();
            if g.index != index {
                g.index = index;
                self.assign(&mut g);
            }
            list.push(g);
        }
        self.programs = list;
        self.rebuild_pat_packets();

        self.pid_map.clear();
        for (i, p) in programs.iter().enumerate() {
            let mut map = |pid: u16| {
                if pid == PID_PAT || pid == PID_SDT || pid >= PID_NULL {
                    return;
                }
                let owners = self.pid_map.entry(pid).or_default();
                if !owners.contains(&i) {
                    owners.push(i);
                }
            };
            map(p.pmt_pid);
            if let Some(pcr) = p.pcr_pid {
                map(pcr);
            }
            for s in &p.streams {
                map(s.pid);
            }
        }
    }

    /// C# `AssignProgramForward`.
    fn assign(&self, g: &mut ProgramOut) {
        g.endpoint = None;
        g.note.clear();
        g.out.clear();
        let Some(fw) = self.forward else {
            return;
        };
        let port = usize::from(fw.base_port) + g.index;
        if port > 65535 {
            g.note = format!("not forwarded: port {port} is out of range");
        } else if let Some(ws) = self
            .whole_stream
            .iter()
            .find(|w| w.port() as usize == port && w.ip() == fw.host)
        {
            g.note = format!("not forwarded: {ws} is the whole-stream forward");
        } else {
            g.endpoint = Some(SocketAddr::new(fw.host, port as u16));
        }
        if !g.note.is_empty() {
            tracing::info!(
                "[LibreSDR] TS program {} (index {}) {}",
                g.service_id,
                g.index,
                g.note
            );
        }
    }

    fn rebuild_pat_packets(&mut self) {
        for g in &mut self.programs {
            g.pat_packet = match (g.endpoint, self.pat_ids) {
                (Some(_), Some((ts_id, version))) => {
                    Some(single_program_pat(ts_id, version, g.service_id, g.pmt_pid))
                }
                _ => None,
            };
        }
    }

    /// Take the PAT ids `datv-ts` found. A PAT that spans packets is never seen whole by
    /// [`route_packet`](Self::route_packet), so these are its only source. `None` keeps what
    /// the router has, as an unlock always did.
    pub fn set_pat_ids(&mut self, ids: Option<(u16, u8)>) {
        if ids.is_some() && self.pat_ids != ids {
            self.pat_ids = ids;
            self.rebuild_pat_packets();
        }
    }

    /// Route one non-null packet (C# `RoutePacket`). `now` is the datagram's timestamp.
    pub fn route_packet(&mut self, now: Duration, p: &[u8], send: &mut Send<'_>) {
        if self.forward.is_none() || self.programs.is_empty() {
            return;
        }
        let pid = pid_of(p);
        if pid == PID_NULL {
            return;
        }
        if let Some(owners) = self.pid_map.get(&pid) {
            for &i in owners {
                if let Some(g) = self.programs.get_mut(i) {
                    if g.endpoint.is_some() {
                        append(g, now, p, send);
                    }
                }
            }
        }
        if pid == PID_PAT {
            if let Some(ids) = parse_pat_ids(p) {
                if self.pat_ids != Some(ids) {
                    self.pat_ids = Some(ids);
                    self.rebuild_pat_packets();
                }
            }
            for g in &mut self.programs {
                let Some(mut pat) = g.pat_packet else {
                    continue;
                };
                pat[3] = 0x10 | (g.pat_cc & 0x0F);
                g.pat_cc = g.pat_cc.wrapping_add(1);
                g.pat_packet = Some(pat);
                append(g, now, &pat, send);
            }
        } else if pid == PID_SDT {
            for g in &mut self.programs {
                if g.endpoint.is_some() {
                    append(g, now, p, send);
                }
            }
        }
    }

    /// Send every output that has been holding data for at least 20 ms.
    pub fn flush_aged(&mut self, now: Duration, send: &mut Send<'_>) {
        for g in &mut self.programs {
            if !g.out.is_empty() && now.saturating_sub(g.out_start) >= PROGRAM_FLUSH {
                flush(g, send);
            }
        }
    }

    /// Send every partly filled output now.
    pub fn flush_all(&mut self, send: &mut Send<'_>) {
        for g in &mut self.programs {
            flush(g, send);
        }
    }
}

fn append(g: &mut ProgramOut, now: Duration, p: &[u8], send: &mut Send<'_>) {
    if g.out.is_empty() {
        g.out_start = now;
    }
    g.out.extend_from_slice(&p[..TS_PACKET_SIZE]);
    if g.out.len() >= UNIT_SIZE {
        flush(g, send);
    }
}

fn flush(g: &mut ProgramOut, send: &mut Send<'_>) {
    if g.out.is_empty() {
        return;
    }
    if let Some(ep) = g.endpoint {
        match send(ep, &g.out) {
            Ok(()) => {
                g.datagrams += 1;
                g.bytes += g.out.len() as u64;
            }
            Err(e) => {
                g.send_errors += 1;
                if !g.send_failure_logged {
                    g.send_failure_logged = true;
                    tracing::warn!(
                        "[LibreSDR] TS program {} forward to {ep} failed: {e}",
                        g.service_id
                    );
                }
            }
        }
    }
    g.out.clear();
}

/// `(transport_stream_id, s[5] & 0x3F)` of a PAT section 0 that starts and ends in this packet,
/// CRC checked. A PAT that spans packets comes from `datv-ts` instead ([`ProgramRouter::set_pat_ids`]).
fn parse_pat_ids(p: &[u8]) -> Option<(u16, u8)> {
    let pusi = p[1] & 0x40 != 0;
    let afc = (p[3] >> 4) & 0x03;
    if !pusi || p[1] & 0x80 != 0 || afc & 0x01 == 0 {
        return None;
    }
    let mut o = 4;
    if afc & 0x02 != 0 {
        o += 1 + usize::from(p[4]);
    }
    if o >= TS_PACKET_SIZE {
        return None;
    }
    o += 1 + usize::from(p[o]); // pointer_field
    if o + 8 > TS_PACKET_SIZE || p[o] != 0x00 {
        return None;
    }
    let len = ((usize::from(p[o + 1]) & 0x0F) << 8) | usize::from(p[o + 2]);
    let end = o + 3 + len;
    if end > TS_PACKET_SIZE || len < 9 || !section_crc_valid(&p[o..end]) || p[o + 6] != 0 {
        return None;
    }
    Some((
        (u16::from(p[o + 3]) << 8) | u16::from(p[o + 4]),
        p[o + 5] & 0x3F,
    ))
}

/// C# `BuildSingleProgramPat` (`TsStreamMonitor.cs:857-885`); the CC is set when it is sent.
pub fn single_program_pat(
    ts_id: u16,
    version: u8,
    service_id: u16,
    pmt_pid: u16,
) -> [u8; TS_PACKET_SIZE] {
    let mut pkt = [0xFFu8; TS_PACKET_SIZE];
    pkt[0] = SYNC_BYTE;
    pkt[1] = 0x40;
    pkt[2] = 0x00;
    pkt[3] = 0x10;
    pkt[4] = 0x00;
    let s = 5;
    pkt[s] = 0x00;
    pkt[s + 1] = 0xB0;
    pkt[s + 2] = 13;
    pkt[s + 3..s + 5].copy_from_slice(&ts_id.to_be_bytes());
    pkt[s + 5] = 0xC0 | (version & 0x3F);
    pkt[s + 6] = 0x00;
    pkt[s + 7] = 0x00;
    pkt[s + 8..s + 10].copy_from_slice(&service_id.to_be_bytes());
    pkt[s + 10] = 0xE0 | ((pmt_pid >> 8) as u8 & 0x1F);
    pkt[s + 11] = pmt_pid as u8;
    let crc = crc32_mpeg2(&pkt[s..s + 12]);
    pkt[s + 12..s + 16].copy_from_slice(&crc.to_be_bytes());
    pkt
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_program_pat_is_valid() {
        let p = single_program_pat(0x1234, 0x03, 2, 0x1010);
        assert_eq!(p[0], 0x47);
        assert!(section_crc_valid(&p[5..5 + 16]));
        assert_eq!(parse_pat_ids(&p), Some((0x1234, 0x03)));
        assert_eq!(p[13..15], [0x00, 0x02]);
        assert_eq!(pid_of(&p[0..]), 0);
    }
}
