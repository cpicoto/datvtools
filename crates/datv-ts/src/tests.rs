// SPDX-License-Identifier: GPL-3.0-or-later
//! Behaviour tests with a small synthetic TS generator.

use std::collections::HashMap;
use std::time::Duration;

use crate::{crc32_mpeg2, TsEvent, TsMonitor, TS_PACKET_SIZE};

// ----------------------------------------------------------------------
// Synthetic TS generator
// ----------------------------------------------------------------------

const PMT_PID: u16 = 0x1000;
const VIDEO_PID: u16 = 0x0100;
const AUDIO_PID: u16 = 0x0101;

fn ms(v: u64) -> Duration {
    Duration::from_millis(v)
}

fn with_crc(mut s: Vec<u8>) -> Vec<u8> {
    let crc = crc32_mpeg2(&s);
    s.extend_from_slice(&crc.to_be_bytes());
    s
}

/// `table_id`, section_length (body + CRC), then the body; CRC appended.
fn section(table_id: u8, syntax_bits: u8, body: &[u8]) -> Vec<u8> {
    let len = body.len() + 4;
    let mut s = vec![table_id, syntax_bits | ((len >> 8) as u8 & 0x0F), len as u8];
    s.extend_from_slice(body);
    with_crc(s)
}

fn pat_section(ts_id: u16, version: u8, programs: &[(u16, u16)]) -> Vec<u8> {
    let mut b = ts_id.to_be_bytes().to_vec();
    b.extend_from_slice(&[0xC1 | (version << 1), 0x00, 0x00]);
    for &(program, pid) in programs {
        b.extend_from_slice(&program.to_be_bytes());
        b.extend_from_slice(&[0xE0 | (pid >> 8) as u8, pid as u8]);
    }
    section(0x00, 0xB0, &b)
}

fn pmt_section(program: u16, pcr: u16, streams: &[(u8, u16, &[u8])]) -> Vec<u8> {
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
    for &(stream_type, pid, desc) in streams {
        b.extend_from_slice(&[
            stream_type,
            0xE0 | (pid >> 8) as u8,
            pid as u8,
            0xF0 | (desc.len() >> 8) as u8,
            desc.len() as u8,
        ]);
        b.extend_from_slice(desc);
    }
    section(0x02, 0xB0, &b)
}

/// SDT actual (0x42) with one service descriptor per service: (service_id, provider, name).
fn sdt_section(ts_id: u16, services: &[(u16, &[u8], &[u8])]) -> Vec<u8> {
    let mut b = ts_id.to_be_bytes().to_vec();
    b.extend_from_slice(&[0xC1, 0x00, 0x00, 0xFF, 0x01, 0xFF]);
    for &(sid, provider, name) in services {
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
struct TsGen {
    cc: HashMap<u16, u8>,
}

impl TsGen {
    fn packet(&mut self, pid: u16, pusi: bool, payload: &[u8]) -> Vec<u8> {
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
        p.resize(TS_PACKET_SIZE, 0xFF);
        p
    }

    fn null(&mut self) -> Vec<u8> {
        let mut p = vec![0x47, 0x1F, 0xFF, 0x10];
        p.resize(TS_PACKET_SIZE, 0xFF);
        p
    }

    /// Video payload packet.
    fn pes(&mut self, pid: u16) -> Vec<u8> {
        self.packet(pid, false, &[0xAA; 184])
    }

    /// One or more sections carried on `pid`, starting in a fresh packet (pointer_field 0).
    fn psi(&mut self, pid: u16, sections: &[&[u8]]) -> Vec<u8> {
        let mut data = vec![0x00];
        for s in sections {
            data.extend_from_slice(s);
        }
        let mut out = Vec::new();
        for (i, chunk) in data.chunks(184).enumerate() {
            out.extend(self.packet(pid, i == 0, chunk));
        }
        out
    }

    /// A station: PAT, PMT, SDT naming it, then a few video packets and null packets.
    fn station(&mut self, name: &str) -> Vec<u8> {
        self.station_raw(name.as_bytes(), b"N0CALL-TX")
    }

    fn station_raw(&mut self, name: &[u8], provider: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(self.psi(0, &[&pat_section(1, 0, &[(1, PMT_PID)])]));
        out.extend(self.psi(
            PMT_PID,
            &[&pmt_section(
                1,
                VIDEO_PID,
                &[(0x1B, VIDEO_PID, &[]), (0x0F, AUDIO_PID, &[])],
            )],
        ));
        out.extend(self.psi(0x11, &[&sdt_section(1, &[(1, provider, name)])]));
        for _ in 0..3 {
            out.extend(self.pes(VIDEO_PID));
            out.extend(self.null());
        }
        out
    }

    /// Video only, no PSI.
    fn video(&mut self, packets: usize) -> Vec<u8> {
        (0..packets).flat_map(|_| self.pes(VIDEO_PID)).collect()
    }
}

fn services(events: &[TsEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            TsEvent::ServiceChanged { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect()
}

fn locks(events: &[TsEvent]) -> Vec<u32> {
    events
        .iter()
        .filter_map(|e| match e {
            TsEvent::Locked { generation } => Some(*generation),
            _ => None,
        })
        .collect()
}

fn unlocks(events: &[TsEvent]) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, TsEvent::Unlocked { .. }))
        .count()
}

fn rtp(seq: u16, csrc: u8, ext_words: Option<u16>, payload: &[u8]) -> Vec<u8> {
    let mut d = vec![0x80 | csrc, 33];
    if ext_words.is_some() {
        d[0] |= 0x10;
    }
    d.extend_from_slice(&seq.to_be_bytes());
    d.extend_from_slice(&[0, 0, 0, 1, 0xDE, 0xAD, 0xBE, 0xEF]);
    for _ in 0..csrc {
        d.extend_from_slice(&[1, 2, 3, 4]);
    }
    if let Some(words) = ext_words {
        d.extend_from_slice(&[0xBE, 0xDE]);
        d.extend_from_slice(&words.to_be_bytes());
        d.extend(std::iter::repeat_n(0x00, usize::from(words) * 4));
    }
    d.extend_from_slice(payload);
    d
}

// ----------------------------------------------------------------------
// Lock / unlock
// ----------------------------------------------------------------------

#[test]
fn locks_and_reads_identity() {
    let mut g = TsGen::default();
    let mut ts = TsMonitor::new();
    let ev = ts.feed(ms(0), &g.station("WW7ATS"));

    assert_eq!(ev.first(), Some(&TsEvent::Locked { generation: 1 }));
    assert!(ev.contains(&TsEvent::PatChanged {
        service_id: 1,
        pmt_pid: PMT_PID
    }));
    assert!(ev.contains(&TsEvent::PmtChanged {
        video_pid: Some(VIDEO_PID),
        video_codec: "H.264".into(),
        audio_pid: Some(AUDIO_PID),
        audio_codec: "AAC".into(),
    }));
    assert!(ev.contains(&TsEvent::ServiceChanged {
        service_id: 1,
        name: "WW7ATS".into(),
        provider: "N0CALL-TX".into(),
    }));

    let st = ts.status();
    assert!(st.locked && st.pat_seen && st.sdt_seen);
    assert_eq!(st.service_name, "WW7ATS");
    assert_eq!(st.provider_name, "N0CALL-TX");
    assert_eq!(st.service_id, Some(1));
    assert_eq!(st.pmt_pid, Some(PMT_PID));
    assert_eq!(st.video_pid, Some(VIDEO_PID));
    assert_eq!(st.audio_pid, Some(AUDIO_PID));
    assert_eq!(st.lock_generation, 1);
    assert_eq!(st.stats.continuity_errors, 0);
    assert_eq!(st.programs.len(), 1);
    assert_eq!(st.programs[0].service_name, "WW7ATS");
    assert_eq!(st.programs[0].pcr_pid, Some(VIDEO_PID));
    assert_eq!(st.programs[0].streams.len(), 2);
}

#[test]
fn null_packets_alone_never_lock() {
    let mut g = TsGen::default();
    let mut ts = TsMonitor::new();
    let nulls: Vec<u8> = (0..7).flat_map(|_| g.null()).collect();
    for t in 0..30 {
        assert!(locks(&ts.feed_datagram(ms(t * 100), &nulls)).is_empty());
        ts.tick(ms(t * 100));
    }
    let st = ts.status();
    assert!(!st.locked);
    assert_eq!(st.stats.total_packets, 7 * 30);
    // C# quirk kept: the bitrate window also runs while unlocked (it is only zeroed at unlock),
    // so null-only input yields a (small, since the window started at 0) non-zero bitrate.
    assert!(st.stats.bitrate_kbps > 0.0);
}

#[test]
fn unlocks_only_after_timeout_and_only_in_tick() {
    let mut g = TsGen::default();
    let mut ts = TsMonitor::new();
    ts.feed(ms(1000), &g.station("WW7ATS"));

    // Exactly the timeout is still flowing (C#: elapsed <= LockTimeoutMs).
    assert!(ts.tick(ms(2500)).is_empty());
    assert!(ts.status().locked);

    // feed() alone never unlocks: a late packet keeps the same lock session and identity.
    ts.feed(ms(2600), &g.video(1));
    assert!(ts.tick(ms(2600)).is_empty());
    assert_eq!(ts.status().lock_generation, 1);
    assert_eq!(ts.status().service_name, "WW7ATS");

    let ev = ts.tick(ms(4101));
    assert_eq!(ev, vec![TsEvent::Unlocked { generation: 1 }]);
    let st = ts.status();
    assert!(!st.locked && !st.pat_seen && !st.sdt_seen);
    assert_eq!(st.service_name, "");
    assert_eq!(st.service_id, None);
    assert_eq!(st.stats.bitrate_kbps, 0.0);
    assert!(st.programs.is_empty());
    // counters survive an unlock
    assert!(st.stats.total_packets > 0);
    // no repeated unlock
    assert!(ts.tick(ms(5000)).is_empty());
}

#[test]
fn configurable_lock_timeout() {
    let mut g = TsGen::default();
    let mut ts = TsMonitor::with_lock_timeout(ms(300));
    ts.feed(ms(0), &g.station("A"));
    assert!(ts.tick(ms(300)).is_empty());
    assert_eq!(unlocks(&ts.tick(ms(301))), 1);
}

#[test]
fn dropout_and_relock_same_station() {
    let mut g = TsGen::default();
    let mut ts = TsMonitor::new();
    let mut events = Vec::new();
    for t in (0..1000).step_by(100) {
        events.extend(ts.feed(ms(t), &g.station("WW7ATS")));
        events.extend(ts.tick(ms(t)));
    }
    // 2 s dropout, ticked every 500 ms
    for t in (1000..3000).step_by(500) {
        events.extend(ts.tick(ms(t)));
    }
    for t in (3000..4000).step_by(100) {
        events.extend(ts.feed(ms(t), &g.station("WW7ATS")));
        events.extend(ts.tick(ms(t)));
    }
    assert_eq!(locks(&events), vec![1, 2]);
    assert_eq!(unlocks(&events), 1);
    // PSI is reset per lock session, so the same name is reported again after the relock.
    assert_eq!(services(&events), vec!["WW7ATS", "WW7ATS"]);
    let st = ts.status();
    assert_eq!(st.lock_generation, 2);
    assert_eq!(st.service_name, "WW7ATS");
    // the CC table was reset with the PSI: the gap is not a continuity error
    assert_eq!(st.stats.continuity_errors, 0);
}

#[test]
fn handoff_between_two_stations_with_gap() {
    let mut a = TsGen::default();
    let mut b = TsGen::default();
    let mut ts = TsMonitor::new();
    let mut events = Vec::new();
    for t in (0..1000).step_by(100) {
        events.extend(ts.feed(ms(t), &a.station("WW7ATS")));
    }
    for t in (1000..3000).step_by(500) {
        events.extend(ts.tick(ms(t)));
    }
    events.extend(ts.feed(ms(3000), &b.station("KF7XYZ")));
    assert_eq!(locks(&events), vec![1, 2]);
    assert_eq!(services(&events), vec!["WW7ATS", "KF7XYZ"]);
    assert_eq!(ts.status().service_name, "KF7XYZ");
}

#[test]
fn handoff_without_dropout_changes_service_in_same_lock() {
    // If the second station's TS replaces the first without the monitor seeing a gap, the new
    // SDT simply overwrites the name in the same lock session (no new Locked event).
    let mut a = TsGen::default();
    let mut ts = TsMonitor::new();
    let mut events = ts.feed(ms(0), &a.station("WW7ATS"));
    events.extend(ts.feed(ms(100), &a.station("WW7ATS"))); // repeated SDT: no event
    events.extend(ts.feed(ms(200), &a.station("KF7XYZ")));
    assert_eq!(locks(&events), vec![1]);
    assert_eq!(services(&events), vec!["WW7ATS", "KF7XYZ"]);
    assert_eq!(ts.status().lock_generation, 1);
}

#[test]
fn provider_change_alone_is_a_service_change() {
    let mut g = TsGen::default();
    let mut ts = TsMonitor::new();
    ts.feed(ms(0), &g.station_raw(b"WW7ATS", b"P1"));
    let ev = ts.feed(ms(10), &g.station_raw(b"WW7ATS", b"P2"));
    assert_eq!(
        ev.iter()
            .filter(|e| matches!(e, TsEvent::ServiceChanged { provider, .. } if provider == "P2"))
            .count(),
        1
    );
}

// ----------------------------------------------------------------------
// SDT edge cases
// ----------------------------------------------------------------------

#[test]
fn empty_sdt_is_not_seen() {
    let mut g = TsGen::default();
    let mut ts = TsMonitor::new();
    let mut d = g.psi(0, &[&pat_section(1, 0, &[(1, PMT_PID)])]);
    d.extend(g.psi(0x11, &[&sdt_section(1, &[])]));
    let ev = ts.feed(ms(0), &d);
    assert_eq!(locks(&ev), vec![1]);
    assert!(services(&ev).is_empty());
    let st = ts.status();
    assert!(st.locked && st.pat_seen && !st.sdt_seen);
    assert_eq!(st.service_name, "");
}

#[test]
fn sdt_with_empty_name_counts_as_seen() {
    let mut g = TsGen::default();
    let mut ts = TsMonitor::new();
    let ev = ts.feed(ms(0), &g.station_raw(b"", b""));
    assert_eq!(services(&ev), vec![""]);
    let st = ts.status();
    assert!(st.sdt_seen);
    assert_eq!(st.service_name, "");
}

#[test]
fn name_going_blank_mid_lock_is_reported() {
    let mut g = TsGen::default();
    let mut ts = TsMonitor::new();
    ts.feed(ms(0), &g.station("WW7ATS"));
    let ev = ts.feed(ms(10), &g.station_raw(b"   ", b""));
    assert_eq!(services(&ev), vec![""]);
    assert!(ts.status().sdt_seen);
}

#[test]
fn crc_corrupt_sdt_ignored() {
    let mut g = TsGen::default();
    let mut ts = TsMonitor::new();
    let mut bad = sdt_section(1, &[(1, b"P", b"BADCALL")]);
    let n = bad.len();
    bad[n - 6] ^= 0x01; // a byte of the name
    let mut d = g.psi(0, &[&pat_section(1, 0, &[(1, PMT_PID)])]);
    d.extend(g.psi(0x11, &[&bad]));
    let ev = ts.feed(ms(0), &d);
    assert!(services(&ev).is_empty());
    assert!(!ts.status().sdt_seen);

    let ev = ts.feed(ms(10), &g.station("WW7ATS"));
    assert_eq!(services(&ev), vec!["WW7ATS"]);
}

#[test]
fn sdt_picks_pat_service_else_first() {
    let mut g = TsGen::default();
    let mut ts = TsMonitor::new();
    let mut d = g.psi(0, &[&pat_section(1, 0, &[(7, PMT_PID)])]);
    d.extend(g.psi(
        0x11,
        &[&sdt_section(
            1,
            &[(3, b"", b"OTHER"), (7, b"", b"MINE"), (9, b"", b"LAST")],
        )],
    ));
    ts.feed(ms(0), &d);
    assert_eq!(ts.status().service_name, "MINE");

    // PAT service missing from the SDT: the first service descriptor wins.
    let mut ts = TsMonitor::new();
    let mut d = g.psi(0, &[&pat_section(1, 0, &[(7, PMT_PID)])]);
    d.extend(g.psi(
        0x11,
        &[&sdt_section(1, &[(3, b"", b"OTHER"), (9, b"", b"LAST")])],
    ));
    ts.feed(ms(0), &d);
    assert_eq!(ts.status().service_name, "OTHER");

    // SDT before any PAT: the first service is taken.
    let mut ts = TsMonitor::new();
    let d = g.psi(
        0x11,
        &[&sdt_section(1, &[(3, b"", b"FIRST"), (7, b"", b"MINE")])],
    );
    ts.feed(ms(0), &d);
    assert_eq!(ts.status().service_name, "FIRST");
}

#[test]
fn dvb_text_prefixes_in_sdt() {
    let mut g = TsGen::default();
    let mut ts = TsMonitor::new();
    ts.feed(ms(0), &g.station_raw(b"\x05 WW7ATS \x86", b"\x15N0CALL"));
    let st = ts.status();
    assert_eq!(st.service_name, "WW7ATS");
    assert_eq!(st.provider_name, "N0CALL");
}

#[test]
fn long_sdt_spanning_packets_and_two_sections_in_one_packet() {
    let mut g = TsGen::default();
    let mut ts = TsMonitor::new();
    let names: Vec<String> = (0..20).map(|i| format!("SERVICE-NUMBER-{i:02}")).collect();
    let list: Vec<(u16, &[u8], &[u8])> = names
        .iter()
        .enumerate()
        .map(|(i, n)| (100 + i as u16, &b"PROVIDER"[..], n.as_bytes()))
        .collect();
    let sdt = sdt_section(1, &list);
    assert!(sdt.len() > 2 * 184);
    let mut d = g.psi(0, &[&pat_section(1, 0, &[(119, PMT_PID)])]);
    d.extend(g.psi(0x11, &[&sdt]));
    ts.feed(ms(0), &d);
    assert_eq!(ts.status().service_name, "SERVICE-NUMBER-19");

    let mut ts = TsMonitor::new();
    let a = sdt_section(1, &[(2, b"", b"OTHER")]);
    let b = sdt_section(1, &[(1, b"", b"W7XYZ")]);
    let mut d = g.psi(0, &[&pat_section(1, 0, &[(1, PMT_PID)])]);
    d.extend(g.psi(0x11, &[&a, &b]));
    assert_eq!(d.len(), 2 * TS_PACKET_SIZE);
    let ev = ts.feed(ms(0), &d);
    assert_eq!(services(&ev), vec!["OTHER", "W7XYZ"]);
    assert_eq!(ts.status().programs.len(), 1);
}

#[test]
fn codec2_voice_is_audio() {
    let mut g = TsGen::default();
    let mut ts = TsMonitor::new();
    let mut d = g.psi(0, &[&pat_section(5, 0, &[(1, 0x640)])]);
    d.extend(g.psi(
        0x640,
        &[&pmt_section(
            1,
            0x641,
            &[
                (0x06, 0x643, b"\x05\x04KLVA"),
                (0x06, 0x642, b"\x05\x04WC2A"),
            ],
        )],
    ));
    ts.feed(ms(0), &d);
    let st = ts.status();
    assert_eq!(
        (st.audio_pid, st.audio_codec.as_str()),
        (Some(0x642), "Codec 2")
    );
}

#[test]
fn multi_program_stream() {
    let mut g = TsGen::default();
    let mut ts = TsMonitor::new();
    let mut d = g.psi(
        0,
        &[&pat_section(5, 0, &[(0, 0x10), (1, 0x1000), (2, 0x1100)])],
    );
    d.extend(g.psi(
        0x1000,
        &[&pmt_section(
            1,
            0x100,
            &[(0x1B, 0x100, &[]), (0x06, 0x101, &[0x6A, 0x00])],
        )],
    ));
    d.extend(g.psi(
        0x1100,
        &[&pmt_section(
            2,
            0x200,
            &[(0x24, 0x200, &[]), (0x03, 0x201, &[])],
        )],
    ));
    d.extend(g.psi(
        0x11,
        &[&sdt_section(5, &[(1, b"", b"ONE"), (2, b"", b"TWO")])],
    ));
    ts.feed(ms(0), &d);
    let st = ts.status();
    assert_eq!(st.service_id, Some(1));
    assert_eq!(st.audio_codec, "AC3");
    assert_eq!(st.programs.len(), 2);
    assert_eq!(st.programs[1].index, 1);
    assert_eq!(st.programs[1].service_name, "TWO");
    assert_eq!(st.programs[1].video_codec, "H.265");
    assert_eq!(st.programs[1].audio_codec, "MPEG");

    // per-program bitrate over the 2 s window
    for t in 1..=21 {
        ts.feed(ms(t * 100), &g.video(10));
    }
    let st = ts.status();
    assert!(st.programs[0].bitrate_kbps > 0.0);
    // program 2 only had its PMT packet in the window
    assert!(st.programs[1].bitrate_kbps < st.programs[0].bitrate_kbps / 100.0);
}

// ----------------------------------------------------------------------
// Counters
// ----------------------------------------------------------------------

#[test]
fn continuity_errors_and_duplicates() {
    let mut g = TsGen::default();
    let mut ts = TsMonitor::new();
    ts.feed(ms(0), &g.video(3));
    let dup = {
        let mut p = g.pes(VIDEO_PID);
        // repeat the previous counter: a duplicate is allowed
        p[3] = 0x10 | ((p[3].wrapping_sub(1)) & 0x0F);
        p
    };
    ts.feed(ms(1), &dup);
    assert_eq!(ts.status().stats.continuity_errors, 0);
    g.pes(VIDEO_PID); // skip one
    ts.feed(ms(2), &g.video(1));
    assert_eq!(ts.status().stats.continuity_errors, 1);
}

#[test]
fn tei_packets_lock_but_are_not_parsed() {
    let mut g = TsGen::default();
    let mut ts = TsMonitor::new();
    let mut d = g.station("WW7ATS");
    for p in d.chunks_mut(TS_PACKET_SIZE) {
        p[1] |= 0x80;
    }
    let ev = ts.feed(ms(0), &d);
    assert_eq!(locks(&ev), vec![1]);
    let st = ts.status();
    assert!(!st.pat_seen && !st.sdt_seen);
    assert_eq!(st.stats.transport_errors, 3 + 3); // PAT, PMT, SDT + 3 video (nulls excluded)
}

#[test]
fn bitrate_estimate() {
    let mut g = TsGen::default();
    let mut ts = TsMonitor::new();
    let mut stats = Vec::new();
    for t in 0..=100 {
        let d = g.video(7);
        for e in ts.feed_datagram(ms(t * 10), &d) {
            if let TsEvent::Stats(s) = e {
                stats.push(s);
            }
        }
    }
    // 101 datagrams of 1316 bytes over 1000 ms
    assert_eq!(stats.len(), 1);
    let kbps = stats[0].bitrate_kbps;
    assert!(
        (kbps - 101.0 * 1316.0 * 8.0 / 1000.0).abs() < 0.01,
        "{kbps}"
    );
}

// ----------------------------------------------------------------------
// Framing: chunk boundaries, RTP, garbage
// ----------------------------------------------------------------------

fn strip_stats(ev: Vec<TsEvent>) -> Vec<TsEvent> {
    ev.into_iter()
        .filter(|e| !matches!(e, TsEvent::Stats(_)))
        .collect()
}

#[test]
fn chunk_boundaries_splitting_packets() {
    let mut g = TsGen::default();
    let mut stream = g.station("WW7ATS");
    stream.extend(g.station("WW7ATS"));
    stream.extend(g.station("KF7XYZ"));

    let mut whole = TsMonitor::new();
    let reference = strip_stats(whole.feed(ms(0), &stream));
    let ref_status = whole.status();
    assert_eq!(services(&reference), vec!["WW7ATS", "KF7XYZ"]);

    // byte by byte
    let mut ts = TsMonitor::new();
    let mut ev = Vec::new();
    for b in &stream {
        ev.extend(ts.feed(ms(0), std::slice::from_ref(b)));
    }
    assert_eq!(strip_stats(ev), reference);
    assert_eq!(ts.status(), ref_status);

    // pseudo-random splits
    let mut rng = XorShift(0x1234_5678);
    for _ in 0..50 {
        let mut ts = TsMonitor::new();
        let mut ev = Vec::new();
        let mut rest = &stream[..];
        while !rest.is_empty() {
            let n = (rng.next() as usize % 600 + 1).min(rest.len());
            ev.extend(ts.feed(ms(0), &rest[..n]));
            rest = &rest[n..];
        }
        assert_eq!(strip_stats(ev), reference);
        assert_eq!(ts.status(), ref_status);
    }
}

#[test]
fn rtp_wrapped_datagrams() {
    let mut g = TsGen::default();
    let stream = g.station("WW7ATS");
    let mut ts = TsMonitor::new();
    let mut ev = Vec::new();
    for (i, chunk) in stream.chunks(TS_PACKET_SIZE * 7).enumerate() {
        let (csrc, ext) = match i % 3 {
            0 => (0, None),
            1 => (2, None),
            _ => (1, Some(2)),
        };
        ev.extend(ts.feed_datagram(ms(i as u64), &rtp(i as u16, csrc, ext, chunk)));
    }
    assert_eq!(locks(&ev), vec![1]);
    assert_eq!(services(&ev), vec!["WW7ATS"]);
    assert_eq!(ts.status().stats.continuity_errors, 0);
    assert_eq!(
        crate::find_payload_start(&rtp(0, 0, None, &stream[..188])),
        Some(12)
    );
    assert_eq!(
        crate::find_payload_start(&rtp(0, 2, Some(1), &stream[..188])),
        Some(12 + 8 + 8)
    );
}

#[test]
fn rtp_without_ts_payload_is_dropped() {
    let mut ts = TsMonitor::new();
    let d = rtp(0, 0, None, &[0x00; 188 * 2]);
    assert!(ts.feed_datagram(ms(0), &d).is_empty());
    assert_eq!(ts.status().stats.total_packets, 0);
}

#[test]
fn datagram_not_starting_with_sync_is_dropped_whole() {
    // C# quirk kept: UDP datagrams are not scanned for a sync byte, only the first byte is checked.
    let mut g = TsGen::default();
    let mut d = vec![0x00, 0x01, 0x02];
    d.extend(g.station("WW7ATS"));
    let mut ts = TsMonitor::new();
    assert!(ts.feed_datagram(ms(0), &d).is_empty());
    assert!(!ts.status().locked);
}

#[test]
fn resync_inside_a_datagram() {
    let mut g = TsGen::default();
    let mut d = g.null();
    d.extend([0x00, 0x11, 0x22]); // junk between packets
    d.extend(g.station("WW7ATS"));
    let mut ts = TsMonitor::new();
    let ev = ts.feed_datagram(ms(0), &d);
    assert_eq!(services(&ev), vec!["WW7ATS"]);
}

#[test]
fn garbage_before_sync_in_stream() {
    let mut g = TsGen::default();
    let mut d: Vec<u8> = (0..500u32).map(|i| (i % 0x40) as u8).collect(); // no 0x47
    d.extend(g.station("WW7ATS"));
    let mut ts = TsMonitor::new();
    let ev = ts.feed(ms(0), &d);
    assert_eq!(locks(&ev), vec![1]);
    assert_eq!(services(&ev), vec!["WW7ATS"]);
}

#[test]
fn garbage_with_false_sync_recovers() {
    // A 0x47 in the garbage is taken as sync (C# does not confirm sync over several packets),
    // which can produce a bogus packet and even a lock; the stream realigns at a later read.
    let mut g = TsGen::default();
    let mut garbage = vec![0x47, 0x01, 0x02, 0x13];
    garbage.extend((0..46u8).map(|i| i % 0x40));
    let mut ts = TsMonitor::new();
    let mut ev = ts.feed(ms(0), &garbage);
    for t in 1..10 {
        ev.extend(ts.feed(ms(t), &g.station("WW7ATS")));
    }
    assert!(services(&ev).contains(&"WW7ATS".to_owned()));
    assert_eq!(ts.status().service_name, "WW7ATS");
}

#[test]
fn reset_clears_counters_and_buffer() {
    let mut g = TsGen::default();
    let mut ts = TsMonitor::new();
    let s = g.station("WW7ATS");
    ts.feed(ms(0), &s[..300]);
    ts.reset();
    let st = ts.status();
    assert!(!st.locked);
    assert_eq!(st.stats.total_packets, 0);
    // the half packet that was buffered is gone; a fresh station still locks as generation 2
    let ev = ts.feed(ms(10), &g.station("WW7ATS"));
    assert_eq!(locks(&ev), vec![2]);
}

// ----------------------------------------------------------------------
// Fuzz-style robustness (deterministic; no extra dependency)
// ----------------------------------------------------------------------

struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

#[test]
fn random_bytes_never_panic() {
    let mut rng = XorShift(0x9E37_79B9_7F4A_7C15);
    let mut stream_ts = TsMonitor::new();
    let mut dgram_ts = TsMonitor::new();
    let mut now = 0u64;
    for _ in 0..3000 {
        let n = rng.next() as usize % 2500;
        let mut d = rng.bytes(n);
        // sprinkle sync bytes on packet boundaries and RTP-looking first bytes
        match rng.next() % 4 {
            0 => {
                for i in (0..d.len()).step_by(TS_PACKET_SIZE) {
                    d[i] = 0x47;
                }
            }
            1 if !d.is_empty() => d[0] = 0x80 | (d[0] & 0x3F),
            _ => {}
        }
        now += rng.next() % 700;
        stream_ts.feed(ms(now), &d);
        dgram_ts.feed_datagram(ms(now), &d);
        stream_ts.tick(ms(now));
        dgram_ts.tick(ms(now));
        let _ = stream_ts.status();
        let _ = dgram_ts.status();
    }
}

#[test]
fn crc_valid_random_sections_never_panic() {
    // Random section bodies with a correct CRC get past the CRC check into the parsers.
    let mut rng = XorShift(0xDEAD_BEEF_CAFE_F00D);
    let mut g = TsGen::default();
    let mut ts = TsMonitor::new();
    for i in 0..4000u64 {
        let table_id = [0x00, 0x02, 0x42][(rng.next() % 3) as usize];
        let body_len = (rng.next() % 400) as usize;
        let mut body = rng.bytes(body_len);
        // keep about half the PATs single-section (section_number s[6] is body[3])
        if body_len > 3 && rng.next().is_multiple_of(2) {
            body[3] = 0;
        }
        let s = section(table_id, 0xB0, &body);
        let pid = match table_id {
            0x00 => 0,
            0x42 => 0x11,
            _ => ts.status().pmt_pid.unwrap_or(PMT_PID),
        };
        let mut d = g.psi(pid, &[&s]);
        if i % 50 == 0 {
            d.extend(g.station("WW7ATS"));
        }
        // random cut point to exercise partial sections
        let cut = (rng.next() as usize) % (d.len() + 1);
        ts.feed(ms(i), &d[..cut]);
        ts.feed(ms(i), &d[cut..]);
        ts.tick(ms(i));
        let _ = ts.status();
    }
}

#[test]
fn mutated_valid_streams_never_panic() {
    let mut rng = XorShift(42);
    let mut g = TsGen::default();
    let mut ts = TsMonitor::new();
    for i in 0..2000u64 {
        let mut d = g.station("WW7ATS");
        for _ in 0..(rng.next() % 8) {
            let at = rng.next() as usize % d.len();
            d[at] = rng.next() as u8;
        }
        if i % 2 == 0 {
            ts.feed(ms(i * 10), &d);
        } else {
            ts.feed_datagram(ms(i * 10), &d);
        }
        ts.tick(ms(i * 10));
    }
}
