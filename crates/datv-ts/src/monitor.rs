// SPDX-License-Identifier: GPL-3.0-or-later
//! The TS monitor state machine: a sans-io port of `LibreSDR/TsStreamMonitor.cs`.
//!
//! Line references (`C#:NNN`) point into `LibreSDR/TsStreamMonitor.cs` on `feature/rust-port`.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use serde::Serialize;

use crate::crc::section_crc_valid;
use crate::dvb_string::decode_dvb_string;
use crate::section::SectionAssembler;

/// Size of one transport stream packet.
pub const TS_PACKET_SIZE: usize = 188;
/// TS sync byte.
pub const SYNC_BYTE: u8 = 0x47;
const PID_PAT: u16 = 0x0000;
const PID_SDT: u16 = 0x0011;
const PID_NULL: u16 = 0x1FFF;
/// The HTTP reader hands packets over in the same 1316-byte (7-packet) units as UDP (C#:262).
const STREAM_CHUNK: usize = TS_PACKET_SIZE * 7;
/// Per-program rate window (C#:124).
const PROGRAM_RATE_WINDOW_MS: f64 = 2000.0;
/// Whole-stream bitrate window (C#:508).
const RATE_WINDOW_MS: f64 = 1000.0;

/// Default lock timeout: no non-null packet for longer than this means unlocked (C#:160,
/// `LibreSdrSettings.LockTimeoutMs` = 1500).
pub const DEFAULT_LOCK_TIMEOUT: Duration = Duration::from_millis(1500);
/// How often the C# polls `GetStatus()` (the only place an unlock is detected):
/// `LibreSDRForm.StatusIntervalMs` = 500 ms. Call [`TsMonitor::tick`] at this cadence for parity.
pub const STATUS_INTERVAL: Duration = Duration::from_millis(500);
/// Consumer rule, not applied here: `LibreSDRForm.IdentityConfirmHoldMs`. Without an SDT in the
/// lock session the (empty) identity is confirmed after this hold.
pub const IDENTITY_CONFIRM_HOLD: Duration = Duration::from_secs(10);

/// One elementary stream of a program, as listed in its PMT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StreamInfo {
    pub pid: u16,
    pub stream_type: u8,
    /// Codec name (`H.264`, `AAC`, ...) or `0xNN` for other stream types.
    pub codec: String,
    pub is_video: bool,
    pub is_audio: bool,
}

/// What the transport stream says about one program of a (multi-program) stream.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProgramInfo {
    /// Position in the PAT, 0-based.
    pub index: usize,
    pub service_id: u16,
    pub pmt_pid: u16,
    /// `None` until the program's PMT has been received.
    pub pcr_pid: Option<u16>,
    pub streams: Vec<StreamInfo>,
    pub video_pid: Option<u16>,
    pub audio_pid: Option<u16>,
    pub video_codec: String,
    pub audio_codec: String,
    /// From the SDT; empty until the SDT names this service.
    pub service_name: String,
    pub provider_name: String,
    /// Packets on this program's PMT, ES and PCR PIDs over roughly the last 2 s.
    pub bitrate_kbps: f64,
}

/// Packet counters and the bitrate estimate.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct TsStats {
    /// Every synced packet, null packets included.
    pub total_packets: u64,
    pub continuity_errors: u64,
    /// Packets with transport_error_indicator set.
    pub transport_errors: u64,
    /// Bytes received (whole datagrams, RTP header and null packets included) over ~1 s windows.
    pub bitrate_kbps: f64,
}

/// Snapshot of what the transport stream currently says (the C# `TsStatus`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TsStatus {
    pub locked: bool,
    pub pat_seen: bool,
    pub sdt_seen: bool,
    /// Station callsign as the C# uses it (already trimmed; no case folding).
    pub service_name: String,
    pub provider_name: String,
    pub service_id: Option<u16>,
    pub pmt_pid: Option<u16>,
    pub video_pid: Option<u16>,
    pub audio_pid: Option<u16>,
    pub video_codec: String,
    pub audio_codec: String,
    pub stats: TsStats,
    /// Incremented every time the stream goes from unlocked to locked.
    pub lock_generation: u32,
    /// Every program in the PAT, in PAT order. Empty until a PAT arrives in this lock session.
    pub programs: Vec<ProgramInfo>,
}

/// Something that changed. PSI events of the datagram that caused a lock come after `Locked`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum TsEvent {
    /// Non-null packets started flowing (a new lock session; PSI starts empty).
    Locked { generation: u32 },
    /// No non-null packet for longer than the lock timeout; all PSI was cleared.
    Unlocked { generation: u32 },
    /// The first program of the PAT changed (or was first seen in this lock session).
    PatChanged { service_id: u16, pmt_pid: u16 },
    /// The first program's PMT gave new video/audio PIDs or codecs.
    PmtChanged {
        video_pid: Option<u16>,
        video_codec: String,
        audio_pid: Option<u16>,
        audio_codec: String,
    },
    /// The SDT named the station (first time in this lock session, or a different name/provider).
    /// `name` may be empty: an SDT service descriptor with an empty name still counts as seen.
    ServiceChanged {
        service_id: u16,
        name: String,
        provider: String,
    },
    /// The program list (PAT) or one program's PMT changed.
    ProgramsChanged { count: usize },
    /// The ~1 s bitrate window rolled over.
    Stats(TsStats),
}

#[derive(Debug, Clone)]
struct ProgramState {
    index: usize,
    service_id: u16,
    pmt_pid: u16,
    pcr_pid: Option<u16>,
    streams: Vec<StreamInfo>,
    video_pid: Option<u16>,
    audio_pid: Option<u16>,
    video_codec: String,
    audio_codec: String,
    window_packets: u64,
    bitrate_kbps: f64,
}

impl ProgramState {
    fn new(service_id: u16, pmt_pid: u16) -> Self {
        Self {
            index: 0,
            service_id,
            pmt_pid,
            pcr_pid: None,
            streams: Vec::new(),
            video_pid: None,
            audio_pid: None,
            video_codec: String::new(),
            audio_codec: String::new(),
            window_packets: 0,
            bitrate_kbps: 0.0,
        }
    }
}

struct SdtEntry {
    service_id: u16,
    provider: String,
    name: String,
    /// First service descriptor in this service's descriptor loop.
    first_in_service: bool,
}

/// Sans-io TS monitor. Feed it bytes with a monotonic timestamp; call [`tick`](Self::tick)
/// periodically (every [`STATUS_INTERVAL`]) to detect the unlock.
#[derive(Debug)]
pub struct TsMonitor {
    lock_timeout: Duration,

    last_cc: Vec<i8>,
    sections: HashMap<u16, SectionAssembler>,

    last_payload: Option<Duration>,
    locked: bool,
    lock_generation: u32,
    pat_seen: bool,
    sdt_seen: bool,
    service_id: Option<u16>,
    pmt_pid: Option<u16>,
    video_pid: Option<u16>,
    audio_pid: Option<u16>,
    video_codec: String,
    audio_codec: String,
    service_name: String,
    provider_name: String,
    total_packets: u64,
    cc_errors: u64,
    tei_errors: u64,
    rate_window_start: Duration,
    rate_window_bytes: u64,
    bitrate_kbps: f64,

    programs: Vec<ProgramState>,
    pmt_pids: HashSet<u16>,
    pid_programs: HashMap<u16, Vec<usize>>,
    sdt_services: HashMap<u16, (String, String)>,
    ts_id: Option<u16>,
    pat_version: Option<u8>,
    program_rate_start: Duration,

    /// Last (name, provider) reported in a `ServiceChanged` this lock session.
    reported_service: Option<(String, String)>,
    /// Tail of the byte stream (HTTP mode) not yet forming a whole packet.
    stream_buf: Vec<u8>,
}

impl Default for TsMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl TsMonitor {
    /// A monitor with the default 1500 ms lock timeout.
    pub fn new() -> Self {
        Self::with_lock_timeout(DEFAULT_LOCK_TIMEOUT)
    }

    pub fn with_lock_timeout(lock_timeout: Duration) -> Self {
        Self {
            lock_timeout,
            last_cc: vec![-1; 8192],
            sections: HashMap::new(),
            last_payload: None,
            locked: false,
            lock_generation: 0,
            pat_seen: false,
            sdt_seen: false,
            service_id: None,
            pmt_pid: None,
            video_pid: None,
            audio_pid: None,
            video_codec: String::new(),
            audio_codec: String::new(),
            service_name: String::new(),
            provider_name: String::new(),
            total_packets: 0,
            cc_errors: 0,
            tei_errors: 0,
            rate_window_start: Duration::ZERO,
            rate_window_bytes: 0,
            bitrate_kbps: 0.0,
            programs: Vec::new(),
            pmt_pids: HashSet::new(),
            pid_programs: HashMap::new(),
            sdt_services: HashMap::new(),
            ts_id: None,
            pat_version: None,
            program_rate_start: Duration::ZERO,
            reported_service: None,
            stream_buf: Vec::new(),
        }
    }

    pub fn lock_timeout(&self) -> Duration {
        self.lock_timeout
    }

    pub fn set_lock_timeout(&mut self, timeout: Duration) {
        self.lock_timeout = timeout;
    }

    pub fn is_locked(&self) -> bool {
        self.locked
    }

    /// Back to the freshly started state, counters included (C# `ResetStream(clearCounters: true)`,
    /// done by `Start`/`StartHttp`). The lock generation keeps counting, as in the C#.
    pub fn reset(&mut self) {
        self.locked = false;
        self.last_payload = None;
        self.bitrate_kbps = 0.0;
        self.reset_psi();
        self.total_packets = 0;
        self.cc_errors = 0;
        self.tei_errors = 0;
        self.stream_buf.clear();
    }

    /// Byte-stream input (the board daemon's HTTP `/stream.ts`): any chunking, garbage allowed.
    /// Port of the C# `HttpReceiveLoop` framing (C#:290-310): find the first sync byte in the
    /// buffered bytes, hand over the whole packets from there in 1316-byte units, keep the tail.
    pub fn feed(&mut self, now: Duration, bytes: &[u8]) -> Vec<TsEvent> {
        let mut events = Vec::new();
        self.stream_buf.extend_from_slice(bytes);
        let Some(start) = self.stream_buf.iter().position(|&b| b == SYNC_BYTE) else {
            self.stream_buf.clear();
            return events;
        };
        let whole = (self.stream_buf.len() - start) / TS_PACKET_SIZE * TS_PACKET_SIZE;
        let buf = std::mem::take(&mut self.stream_buf);
        for chunk in buf[start..start + whole].chunks(STREAM_CHUNK) {
            self.process_datagram(now, chunk, &mut events);
        }
        let mut buf = buf;
        buf.drain(..start + whole);
        self.stream_buf = buf;
        events
    }

    /// Datagram input (UDP): one datagram of raw TS or RTP/TS. A datagram that neither starts
    /// with a sync byte nor is RTP carrying TS is dropped whole (C#:465-469, `FindPayloadStart`);
    /// a partial packet at its end is dropped; nothing is carried to the next datagram.
    pub fn feed_datagram(&mut self, now: Duration, datagram: &[u8]) -> Vec<TsEvent> {
        let mut events = Vec::new();
        self.process_datagram(now, datagram, &mut events);
        events
    }

    /// Evaluates the lock timeout (C# `GetStatus`, C#:355-368). The unlock is only ever detected
    /// here, never in `feed`, because no packets arrive while unlocked: a gap longer than the
    /// timeout that ends before the next `tick` does not unlock (same as the C# 500 ms UI timer).
    pub fn tick(&mut self, now: Duration) -> Vec<TsEvent> {
        let mut events = Vec::new();
        let flowing = self
            .last_payload
            .is_some_and(|t| now.saturating_sub(t) <= self.lock_timeout);
        if self.locked && !flowing {
            self.locked = false;
            self.bitrate_kbps = 0.0;
            self.reset_psi();
            tracing::debug!(generation = self.lock_generation, "TS unlocked");
            events.push(TsEvent::Unlocked {
                generation: self.lock_generation,
            });
        }
        events
    }

    /// Current state. Call [`tick`](Self::tick) first to apply the lock timeout.
    pub fn status(&self) -> TsStatus {
        TsStatus {
            locked: self.locked,
            pat_seen: self.pat_seen,
            sdt_seen: self.sdt_seen,
            service_name: self.service_name.clone(),
            provider_name: self.provider_name.clone(),
            service_id: self.service_id,
            pmt_pid: self.pmt_pid,
            video_pid: self.video_pid,
            audio_pid: self.audio_pid,
            video_codec: self.video_codec.clone(),
            audio_codec: self.audio_codec.clone(),
            stats: self.stats(),
            lock_generation: self.lock_generation,
            programs: self
                .programs
                .iter()
                .map(|g| {
                    let (name, provider) = self
                        .sdt_services
                        .get(&g.service_id)
                        .cloned()
                        .unwrap_or_default();
                    ProgramInfo {
                        index: g.index,
                        service_id: g.service_id,
                        pmt_pid: g.pmt_pid,
                        pcr_pid: g.pcr_pid,
                        streams: g.streams.clone(),
                        video_pid: g.video_pid,
                        audio_pid: g.audio_pid,
                        video_codec: g.video_codec.clone(),
                        audio_codec: g.audio_codec.clone(),
                        service_name: name,
                        provider_name: provider,
                        bitrate_kbps: g.bitrate_kbps,
                    }
                })
                .collect(),
        }
    }

    /// `(transport_stream_id, version_number|current_next_indicator)` of the PAT the program
    /// list was taken from (also when that PAT spans packets); `None` before a PAT or after an
    /// unlock.
    pub fn pat_ids(&self) -> Option<(u16, u8)> {
        self.ts_id.zip(self.pat_version)
    }

    pub fn stats(&self) -> TsStats {
        TsStats {
            total_packets: self.total_packets,
            continuity_errors: self.cc_errors,
            transport_errors: self.tei_errors,
            bitrate_kbps: self.bitrate_kbps,
        }
    }

    // ------------------------------------------------------------------
    // Datagram / packet processing
    // ------------------------------------------------------------------

    /// C# `ProcessDatagram` (C#:463-535), minus the per-program forwarding.
    fn process_datagram(&mut self, now: Duration, data: &[u8], events: &mut Vec<TsEvent>) {
        let Some(mut offset) = find_payload_start(data) else {
            return;
        };

        if !self.locked {
            // A new lock session always starts with empty PSI so the identity is fresh.
            self.reset_psi();
        }

        let mut psi_events = Vec::new();
        let mut saw_payload = false;
        while offset + TS_PACKET_SIZE <= data.len() {
            if data[offset] != SYNC_BYTE {
                offset += 1; // resync
                continue;
            }
            saw_payload |=
                self.process_packet(&data[offset..offset + TS_PACKET_SIZE], &mut psi_events);
            offset += TS_PACKET_SIZE;
        }

        if saw_payload {
            if !self.locked {
                self.locked = true;
                self.lock_generation = self.lock_generation.wrapping_add(1);
                self.rate_window_start = now;
                self.rate_window_bytes = 0;
                self.program_rate_start = now;
                tracing::debug!(generation = self.lock_generation, "TS locked");
                events.push(TsEvent::Locked {
                    generation: self.lock_generation,
                });
            }
            self.last_payload = Some(now);
        }
        events.append(&mut psi_events);

        self.rate_window_bytes += data.len() as u64;
        let window_ms = elapsed_ms(self.rate_window_start, now);
        if window_ms >= RATE_WINDOW_MS {
            self.bitrate_kbps = self.rate_window_bytes as f64 * 8.0 / window_ms;
            self.rate_window_start = now;
            self.rate_window_bytes = 0;
            events.push(TsEvent::Stats(self.stats()));
        }

        let program_window_ms = elapsed_ms(self.program_rate_start, now);
        if program_window_ms >= PROGRAM_RATE_WINDOW_MS {
            for g in &mut self.programs {
                g.bitrate_kbps =
                    (g.window_packets * TS_PACKET_SIZE as u64) as f64 * 8.0 / program_window_ms;
                g.window_packets = 0;
            }
            self.program_rate_start = now;
        }
    }

    /// Returns true when the packet carries a real (non-null) PID (C#:573-584). TEI packets count.
    fn process_packet(&mut self, p: &[u8], events: &mut Vec<TsEvent>) -> bool {
        self.total_packets += 1;
        let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
        if pid == PID_NULL {
            return false;
        }
        self.parse_packet(p, pid, events);
        if let Some(owners) = self.pid_programs.get(&pid) {
            for &i in owners {
                if let Some(g) = self.programs.get_mut(i) {
                    g.window_packets += 1;
                }
            }
        }
        true
    }

    /// Continuity / error counters and PSI of one non-null packet (C#:587-639).
    fn parse_packet(&mut self, p: &[u8], pid: u16, events: &mut Vec<TsEvent>) {
        let tei = p[1] & 0x80 != 0;
        let pusi = p[1] & 0x40 != 0;
        let afc = (p[3] >> 4) & 0x03;
        let cc = (p[3] & 0x0F) as i8;

        if tei {
            self.tei_errors += 1;
            return; // the demod still produces the stream, but don't trust its contents
        }

        if afc & 0x01 == 0 {
            return;
        }
        let last = self.last_cc[usize::from(pid)];
        if last >= 0 && ((last + 1) & 0x0F) != cc && last != cc {
            self.cc_errors += 1;
        }
        self.last_cc[usize::from(pid)] = cc;

        let mut payload = 4;
        if afc & 0x02 != 0 {
            payload += 1 + usize::from(p[4]);
        }
        if payload >= TS_PACKET_SIZE {
            return;
        }

        if pid == PID_PAT
            || pid == PID_SDT
            || Some(pid) == self.pmt_pid
            || self.pmt_pids.contains(&pid)
        {
            let mut done = Vec::new();
            self.sections.entry(pid).or_default().push(
                &p[payload..TS_PACKET_SIZE],
                pusi,
                &mut done,
            );
            for section in done {
                self.handle_section(pid, &section, events);
            }
        }
    }

    // ------------------------------------------------------------------
    // PSI
    // ------------------------------------------------------------------

    /// C# `HandleSection` (C#:753-769).
    fn handle_section(&mut self, pid: u16, s: &[u8], events: &mut Vec<TsEvent>) {
        if !section_crc_valid(s) {
            return;
        }
        let table_id = s[0];
        if table_id == 0x02 && self.pmt_pids.contains(&pid) {
            self.parse_program_pmt(pid, s, events);
        }

        if pid == PID_PAT && table_id == 0x00 {
            self.parse_pat(s, events);
        } else if Some(pid) == self.pmt_pid && table_id == 0x02 {
            self.parse_pmt(s, events);
        } else if pid == PID_SDT && table_id == 0x42 {
            let entries = sdt_entries(s);
            self.record_sdt_services(&entries);
            self.parse_sdt(entries, events);
        }
    }

    /// First program of the PAT (C#:771-795). Sections are at least 8 bytes (CRC check).
    fn parse_pat(&mut self, s: &[u8], events: &mut Vec<TsEvent>) {
        self.update_programs(s, events);

        let end = s.len() - 4;
        let mut i = 8;
        while i + 4 <= end {
            let program = u16::from_be_bytes([s[i], s[i + 1]]);
            let pid = (u16::from(s[i + 2] & 0x1F) << 8) | u16::from(s[i + 3]);
            if program == 0 {
                i += 4;
                continue; // NIT
            }
            let changed = Some(pid) != self.pmt_pid || Some(program) != self.service_id;
            if Some(pid) != self.pmt_pid {
                if let Some(old) = self.pmt_pid {
                    self.sections.remove(&old);
                }
                self.pmt_pid = Some(pid);
                self.video_pid = None;
                self.audio_pid = None;
                self.video_codec.clear();
                self.audio_codec.clear();
            }
            self.service_id = Some(program);
            self.pat_seen = true;
            if changed {
                events.push(TsEvent::PatChanged {
                    service_id: program,
                    pmt_pid: pid,
                });
            }
            return;
        }
    }

    /// Keeps `programs` in step with the PAT (C#:798-854).
    fn update_programs(&mut self, s: &[u8], events: &mut Vec<TsEvent>) {
        if s[6] != 0 {
            return; // a PAT of several sections: the list follows the first one
        }
        let ts_id = u16::from_be_bytes([s[3], s[4]]);
        let version = s[5] & 0x3F; // version_number + current_next_indicator
        let end = s.len() - 4;

        let mut entries: Vec<(u16, u16)> = Vec::new();
        let mut i = 8;
        while i + 4 <= end {
            let program = u16::from_be_bytes([s[i], s[i + 1]]);
            let pid = (u16::from(s[i + 2] & 0x1F) << 8) | u16::from(s[i + 3]);
            if program != 0 {
                entries.push((program, pid));
            }
            i += 4;
        }

        let same = Some(ts_id) == self.ts_id
            && Some(version) == self.pat_version
            && entries.len() == self.programs.len()
            && entries
                .iter()
                .zip(&self.programs)
                .all(|(&(sid, pmt), g)| g.service_id == sid && g.pmt_pid == pmt);
        if same {
            return;
        }

        // A program that is still there keeps its PMT contents and counters.
        let mut old: Vec<Option<ProgramState>> = std::mem::take(&mut self.programs)
            .into_iter()
            .map(Some)
            .collect();
        let mut list = Vec::with_capacity(entries.len());
        for &(sid, pmt) in &entries {
            let mut g = old
                .iter_mut()
                .find(|o| matches!(o, Some(g) if g.service_id == sid && g.pmt_pid == pmt))
                .and_then(Option::take)
                .unwrap_or_else(|| ProgramState::new(sid, pmt));
            g.index = list.len();
            list.push(g);
        }

        let stale: Vec<u16> = self
            .pmt_pids
            .iter()
            .copied()
            .filter(|&pid| Some(pid) != self.pmt_pid && !entries.iter().any(|e| e.1 == pid))
            .collect();
        for pid in stale {
            self.sections.remove(&pid);
        }
        self.pmt_pids = list.iter().map(|g| g.pmt_pid).collect();

        self.programs = list;
        self.ts_id = Some(ts_id);
        self.pat_version = Some(version);
        self.rebuild_pid_map();
        events.push(TsEvent::ProgramsChanged {
            count: self.programs.len(),
        });
    }

    /// PID -> programs owning it (PMT, ES, PCR), for the per-program rate (C#:888-909).
    fn rebuild_pid_map(&mut self) {
        let mut map: HashMap<u16, Vec<usize>> = HashMap::new();
        let mut add = |pid: Option<u16>, i: usize| {
            // PAT and SDT have their own handling; the null PID / "no PCR" carry nothing.
            if let Some(pid) = pid.filter(|&p| p > PID_PAT && p != PID_SDT && p < PID_NULL) {
                let owners = map.entry(pid).or_default();
                if !owners.contains(&i) {
                    owners.push(i);
                }
            }
        };
        for (i, g) in self.programs.iter().enumerate() {
            add(Some(g.pmt_pid), i);
            add(g.pcr_pid, i);
            for es in &g.streams {
                add(Some(es.pid), i);
            }
        }
        self.pid_programs = map;
    }

    /// A PMT on a PMT PID of the PAT fills in the program it names (C#:911-974).
    fn parse_program_pmt(&mut self, pmt_pid: u16, s: &[u8], events: &mut Vec<TsEvent>) {
        if s.len() < 16 {
            return;
        }
        let program_number = u16::from_be_bytes([s[3], s[4]]);
        let Some(gi) = self
            .programs
            .iter()
            .position(|g| g.pmt_pid == pmt_pid && g.service_id == program_number)
        else {
            return;
        };
        let pcr_pid = (u16::from(s[8] & 0x1F) << 8) | u16::from(s[9]);
        let pmt = parse_pmt_streams(s);

        let g = &mut self.programs[gi];
        let changed = Some(pcr_pid) != g.pcr_pid
            || pmt.streams.len() != g.streams.len()
            || pmt.streams.iter().zip(&g.streams).any(|(a, b)| {
                a.pid != b.pid || a.stream_type != b.stream_type || a.codec != b.codec
            });
        if !changed {
            return;
        }
        g.pcr_pid = Some(pcr_pid);
        g.streams = pmt.streams;
        g.video_pid = pmt.video_pid;
        g.audio_pid = pmt.audio_pid;
        g.video_codec = pmt.video_codec;
        g.audio_codec = pmt.audio_codec;
        self.rebuild_pid_map();
        events.push(TsEvent::ProgramsChanged {
            count: self.programs.len(),
        });
    }

    /// The first program's PMT (C#:976-1004).
    fn parse_pmt(&mut self, s: &[u8], events: &mut Vec<TsEvent>) {
        if s.len() < 12 {
            // The C# throws IndexOutOfRange here (s[10]) and drops the rest of the datagram.
            return;
        }
        let pmt = parse_pmt_streams(s);
        let changed = pmt.video_pid != self.video_pid
            || pmt.audio_pid != self.audio_pid
            || pmt.video_codec != self.video_codec
            || pmt.audio_codec != self.audio_codec;
        self.video_pid = pmt.video_pid;
        self.audio_pid = pmt.audio_pid;
        self.video_codec = pmt.video_codec;
        self.audio_codec = pmt.audio_codec;
        if changed {
            events.push(TsEvent::PmtChanged {
                video_pid: self.video_pid,
                video_codec: self.video_codec.clone(),
                audio_pid: self.audio_pid,
                audio_codec: self.audio_codec.clone(),
            });
        }
    }

    /// Name and provider of every service, first service descriptor of each (C#:1007-1037).
    fn record_sdt_services(&mut self, entries: &[SdtEntry]) {
        for e in entries.iter().filter(|e| e.first_in_service) {
            self.sdt_services
                .insert(e.service_id, (e.name.clone(), e.provider.clone()));
        }
    }

    /// Station name (C#:1039-1086): the service descriptor of the PAT's first program, or of
    /// any service while no PAT has been seen; otherwise the first service descriptor in the SDT.
    /// An SDT without any service descriptor changes nothing (`sdt_seen` stays as it was).
    fn parse_sdt(&mut self, entries: Vec<SdtEntry>, events: &mut Vec<TsEvent>) {
        let mut first: Option<SdtEntry> = None;
        let mut chosen: Option<SdtEntry> = None;
        for e in entries {
            if Some(e.service_id) == self.service_id || self.service_id.is_none() {
                chosen = Some(e);
                break;
            }
            if first.is_none() {
                first = Some(e);
            }
        }
        let Some(e) = chosen.or(first) else {
            return;
        };
        let newly_seen = !self.sdt_seen;
        self.service_name = e.name;
        self.provider_name = e.provider;
        self.sdt_seen = true;

        let current = (self.service_name.clone(), self.provider_name.clone());
        if newly_seen || self.reported_service.as_ref() != Some(&current) {
            events.push(TsEvent::ServiceChanged {
                service_id: e.service_id,
                name: current.0.clone(),
                provider: current.1.clone(),
            });
            self.reported_service = Some(current);
        }
    }

    /// C# `ResetPsi` (C#:1171-1184), plus the event bookkeeping.
    fn reset_psi(&mut self) {
        self.sections.clear();
        self.last_cc.fill(-1);
        self.pat_seen = false;
        self.sdt_seen = false;
        self.service_id = None;
        self.pmt_pid = None;
        self.video_pid = None;
        self.audio_pid = None;
        self.video_codec.clear();
        self.audio_codec.clear();
        self.service_name.clear();
        self.provider_name.clear();
        self.programs.clear();
        self.pmt_pids.clear();
        self.sdt_services.clear();
        self.pid_programs.clear();
        self.ts_id = None;
        self.pat_version = None;
        self.reported_service = None;
    }
}

fn elapsed_ms(from: Duration, to: Duration) -> f64 {
    to.saturating_sub(from).as_secs_f64() * 1000.0
}

/// Offset of the first TS packet: 0 for raw TS, past the header for RTP (C#:550-570).
///
/// RTP: version 2 (top bits `10`), 12-byte header + 4 bytes per CSRC + the optional extension,
/// accepted only when a sync byte follows the header. The RTP sequence number, payload type
/// and timestamp are not checked, so lost or reordered RTP packets are not detected here.
pub fn find_payload_start(data: &[u8]) -> Option<usize> {
    if data.len() >= TS_PACKET_SIZE && data[0] == SYNC_BYTE {
        return Some(0);
    }
    if data.len() >= 12 + TS_PACKET_SIZE && data[0] & 0xC0 == 0x80 {
        let mut header_len = 12 + usize::from(data[0] & 0x0F) * 4;
        if data[0] & 0x10 != 0 && data.len() >= header_len + 4 {
            let words =
                (usize::from(data[header_len + 2]) << 8) | usize::from(data[header_len + 3]);
            header_len += 4 + words * 4;
        }
        if header_len < data.len() && data[header_len] == SYNC_BYTE {
            return Some(header_len);
        }
    }
    None
}

struct PmtStreams {
    streams: Vec<StreamInfo>,
    video_pid: Option<u16>,
    audio_pid: Option<u16>,
    video_codec: String,
    audio_codec: String,
}

/// The ES loop of a PMT section (at least 12 bytes). First video and first audio stream win
/// (C#:932-958 and C#:984-1001; the video stream types are never audio types, so the two C#
/// loops give the same result).
fn parse_pmt_streams(s: &[u8]) -> PmtStreams {
    let end = s.len() - 4;
    let program_info_length = (usize::from(s[10] & 0x0F) << 8) | usize::from(s[11]);
    let mut i = 12 + program_info_length;
    let mut out = PmtStreams {
        streams: Vec::new(),
        video_pid: None,
        audio_pid: None,
        video_codec: String::new(),
        audio_codec: String::new(),
    };
    while i + 5 <= end {
        let stream_type = s[i];
        let pid = (u16::from(s[i + 1] & 0x1F) << 8) | u16::from(s[i + 2]);
        let es_info_length = (usize::from(s[i + 3] & 0x0F) << 8) | usize::from(s[i + 4]);
        let desc_start = i + 5;
        let desc_end = (desc_start + es_info_length).min(end);

        let v = video_codec_name(stream_type);
        let a = if v.is_none() {
            audio_codec_name(stream_type, s, desc_start, desc_end)
        } else {
            None
        };
        if let (Some(v), None) = (v, out.video_pid) {
            out.video_pid = Some(pid);
            out.video_codec = v.to_owned();
        } else if let (Some(a), None) = (a, out.audio_pid) {
            out.audio_pid = Some(pid);
            out.audio_codec = a.to_owned();
        }
        out.streams.push(StreamInfo {
            pid,
            stream_type,
            codec: v
                .or(a)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("0x{stream_type:02X}")),
            is_video: v.is_some(),
            is_audio: a.is_some(),
        });
        i = desc_start + es_info_length;
    }
    out
}

fn video_codec_name(stream_type: u8) -> Option<&'static str> {
    match stream_type {
        0x01 => Some("MPEG1"),
        0x02 => Some("MPEG2"),
        0x1B => Some("H.264"),
        0x24 => Some("H.265"),
        _ => None,
    }
}

fn audio_codec_name(
    stream_type: u8,
    s: &[u8],
    desc_start: usize,
    desc_end: usize,
) -> Option<&'static str> {
    match stream_type {
        0x03 | 0x04 => Some("MPEG"),
        0x0F => Some("AAC"),
        0x11 => Some("AAC-LATM"),
        0x81 => Some("AC3"),
        0x06 => {
            let mut d = desc_start;
            while d + 2 <= desc_end {
                match s[d] {
                    // registration "WC2A": voice of the WW7ATS firmware in narrow channels
                    0x05 if s[d..desc_end].starts_with(b"\x05\x04WC2A") => return Some("Codec 2"),
                    0x6A => return Some("AC3"),
                    0x7A => return Some("E-AC3"),
                    0x7C => return Some("AAC"),
                    _ => {}
                }
                d += 2 + usize::from(s[d + 1]);
            }
            None
        }
        _ => None,
    }
}

/// C# `DecodeDvbString(s, offset, length)` argument checks: a non-positive length or a range
/// past the section yields "".
fn decode_at(s: &[u8], offset: usize, length: isize) -> String {
    if length <= 0 {
        return String::new();
    }
    match s.get(offset..offset + length.unsigned_abs()) {
        Some(bytes) => decode_dvb_string(bytes),
        None => String::new(),
    }
}

/// Every service descriptor (tag 0x48) of an SDT section, in order (C#:1011-1035, 1045-1076).
/// The service name is bounded by the end of the service's descriptor loop, not by the end of
/// the descriptor itself, exactly as in the C#.
fn sdt_entries(s: &[u8]) -> Vec<SdtEntry> {
    let mut out = Vec::new();
    let end = s.len() - 4;
    let mut i = 11;
    while i + 5 <= end {
        let service_id = u16::from_be_bytes([s[i], s[i + 1]]);
        let loop_length = (usize::from(s[i + 3] & 0x0F) << 8) | usize::from(s[i + 4]);
        let mut d = i + 5;
        let d_end = (d + loop_length).min(end);
        let mut first_in_service = true;

        while d + 2 <= d_end {
            let tag = s[d];
            let len = usize::from(s[d + 1]);
            if tag == 0x48 && d + 2 + len <= d_end && len >= 3 {
                let mut q = d + 3; // skip tag, length, service_type
                let provider_len = usize::from(s[q]);
                q += 1;
                let provider = decode_at(
                    s,
                    q,
                    (provider_len as isize).min(d_end as isize - q as isize),
                );
                q += provider_len;
                let name_len = if q < d_end {
                    q += 1;
                    usize::from(s[q - 1])
                } else {
                    0
                };
                let name = decode_at(s, q, (name_len as isize).min(d_end as isize - q as isize));
                out.push(SdtEntry {
                    service_id,
                    provider,
                    name,
                    first_in_service,
                });
                first_in_service = false;
            }
            d += 2 + len;
        }
        i += 5 + loop_length;
    }
    out
}
