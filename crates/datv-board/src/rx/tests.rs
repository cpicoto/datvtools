// SPDX-License-Identifier: GPL-3.0-or-later
//! Core-level tests: no tasks, no clocks, explicit timestamps.

#![allow(clippy::unwrap_used)]

use std::net::{SocketAddr, UdpSocket};
use std::time::Duration;

use tokio::sync::broadcast;

use super::*;

#[path = "../../tests/common/tsgen.rs"]
mod tsgen;
use tsgen::{pid_of, TsGen, TS};

fn ms(v: u64) -> Duration {
    Duration::from_millis(v)
}

fn core(cfg: &BoardRxConfig) -> Core {
    let (e, _) = broadcast::channel(16);
    let (t, _) = broadcast::channel(16);
    Core::new(cfg, e, t).unwrap()
}

/// Two receiving sockets on consecutive loopback ports.
fn consecutive_pair() -> (u16, UdpSocket, UdpSocket) {
    for _ in 0..200 {
        let a = UdpSocket::bind("127.0.0.1:0").unwrap();
        let p = a.local_addr().unwrap().port();
        if p == u16::MAX {
            continue;
        }
        if let Ok(b) = UdpSocket::bind(("127.0.0.1", p + 1)) {
            for s in [&a, &b] {
                s.set_read_timeout(Some(ms(200))).unwrap();
            }
            return (p, a, b);
        }
    }
    panic!("no consecutive free ports");
}

fn drain(s: &UdpSocket) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = [0u8; 2048];
    while let Ok(n) = s.recv(&mut buf) {
        out.push(buf[..n].to_vec());
    }
    out
}

#[test]
fn locks_names_and_unlocks_on_tick() {
    let cfg = BoardRxConfig::http("SDR101", "http://127.0.0.1:1/stream.ts");
    let mut c = core(&cfg);
    let mut g = TsGen::default();
    let bytes = g.station("N0CALL", 20);
    // split at an odd place: framing must carry the tail
    assert!(c.ingest_stream(ms(0), &bytes[..1000]));
    c.ingest_stream(ms(10), &bytes[1000..]);
    let s = c.snapshot();
    assert!(s.ts.locked);
    assert_eq!(s.ts.service_name, "N0CALL");
    assert_eq!(s.bytes_in, bytes.len() as u64);
    c.tick(ms(1500));
    assert!(
        c.snapshot().ts.locked,
        "exactly the timeout is still locked"
    );
    c.tick(ms(2000));
    let s = c.snapshot();
    assert!(!s.ts.locked);
    assert_eq!(s.ts.service_name, "");
}

#[test]
fn per_program_forwarding() {
    let (base, rx0, rx1) = consecutive_pair();
    let mut cfg = BoardRxConfig::http("SDR101", "http://127.0.0.1:1/stream.ts");
    cfg.program_forward = Some(ProgramForward {
        host: "127.0.0.1".parse().unwrap(),
        base_port: base,
    });
    let mut c = core(&cfg);
    let mut g = TsGen::default();
    let programs = [(1, 0x1000, 0x100, "ONE"), (2, 0x1010, 0x200, "TWO")];
    let mut t = 0;
    for _ in 0..5 {
        let b = g.multi(&programs, 10);
        c.ingest_stream(ms(t), &b);
        t += 30; // > 20 ms: aged partial datagrams go out at the next datagram
    }
    c.router
        .flush_all(&mut |a, d| send_on(&c.sock_v4, &c.sock_v6, a, d));

    let s = c.snapshot();
    assert_eq!(s.program_outputs.len(), 2);
    assert_eq!(s.program_outputs[0].endpoint, format!("127.0.0.1:{base}"));
    assert_eq!(
        s.program_outputs[1].endpoint,
        format!("127.0.0.1:{}", base + 1)
    );

    for (rx, (sid, pmt, vid, _)) in [(&rx0, programs[0]), (&rx1, programs[1])] {
        let grams = drain(rx);
        assert!(!grams.is_empty());
        let mut pats = 0;
        let mut videos = 0;
        let mut last_pat_cc: Option<u8> = None;
        for d in &grams {
            assert!(d.len() % TS == 0 && d.len() <= UNIT_SIZE && !d.is_empty());
            for p in d.chunks(TS) {
                let pid = pid_of(p);
                assert!(
                    [0, 0x11, pmt, vid].contains(&pid),
                    "program {sid} got foreign PID {pid:#x}"
                );
                if pid == 0 {
                    pats += 1;
                    // single-program PAT: one entry, our program
                    assert_eq!(p[7], 13, "section_length");
                    assert_eq!(u16::from_be_bytes([p[13], p[14]]), sid);
                    assert_eq!(u16::from_be_bytes([p[15], p[16]]) & 0x1FFF, pmt);
                    assert_eq!(u16::from_be_bytes([p[8], p[9]]), 7, "ts id kept");
                    let cc = p[3] & 0x0F;
                    if let Some(l) = last_pat_cc {
                        assert_eq!(cc, (l + 1) & 0x0F);
                    }
                    last_pat_cc = Some(cc);
                }
                if pid == vid {
                    videos += 1;
                }
            }
        }
        // The PAT of the first datagram only builds the table: 4 of 5 PATs are re-sent.
        assert!(pats >= 4, "pats {pats}");
        assert!(videos >= 40, "videos {videos}");
    }
}

#[test]
fn program_port_equal_to_whole_stream_output_is_skipped() {
    let mut cfg = BoardRxConfig::http("SDR101", "http://127.0.0.1:1/stream.ts");
    // Own both ports: the whole-stream output must not land on another test's socket (Windows
    // hands out ephemeral ports sequentially, so an unbound port+1 is often a neighbour's).
    let (port, _sink, _whole) = consecutive_pair();
    cfg.udp_outputs = vec![SocketAddr::from(([127, 0, 0, 1], port + 1))];
    cfg.program_forward = Some(ProgramForward {
        host: "127.0.0.1".parse().unwrap(),
        base_port: port,
    });
    let mut c = core(&cfg);
    let mut g = TsGen::default();
    let programs = [(1, 0x1000, 0x100, "ONE"), (2, 0x1010, 0x200, "TWO")];
    c.ingest_stream(ms(0), &g.multi(&programs, 2));
    let s = c.snapshot();
    assert_eq!(s.program_outputs[0].note, "");
    assert!(s.program_outputs[1]
        .note
        .contains("is the whole-stream forward"));
    assert_eq!(s.program_outputs[1].endpoint, "");
}

#[test]
fn udp_datagrams_are_forwarded_as_received() {
    let sink = UdpSocket::bind("127.0.0.1:0").unwrap();
    sink.set_read_timeout(Some(ms(200))).unwrap();
    let mut cfg = BoardRxConfig::udp("SDR101", "127.0.0.1".parse().unwrap(), 1);
    cfg.udp_outputs = vec![sink.local_addr().unwrap()];
    let mut c = core(&cfg);
    let mut g = TsGen::default();
    // RTP header + 7 packets: forwarded including the header, and still parsed
    let ts: Vec<u8> = g.station("RTPCALL", 3);
    let mut rtp = vec![0x80, 33, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1];
    rtp.extend_from_slice(&ts[..7 * TS]);
    c.ingest_datagram(ms(0), &rtp);
    let mut rtp2 = vec![0x80, 33, 0, 2, 0, 0, 0, 0, 0, 0, 0, 1];
    rtp2.extend_from_slice(&ts[7 * TS..]);
    c.ingest_datagram(ms(1), &rtp2);
    let got = drain(&sink);
    assert_eq!(got, vec![rtp, rtp2]);
    let s = c.snapshot();
    assert!(s.ts.locked);
    assert_eq!(s.ts.service_name, "RTPCALL");
    assert_eq!(s.outputs[0].datagrams, 2);
}

#[tokio::test]
async fn local_feed_from_another_thread() {
    let cfg = BoardRxConfig::local("SDR103", "hackrf", "hackrf://0000000000000000");
    let rx = BoardRx::start(cfg).await.unwrap();
    let feed = rx.local_feed();
    assert_eq!(rx.status().borrow().input, "hackrf://0000000000000000");
    assert!(!rx.status().borrow().connected);
    let ts = TsGen::default().station("NOCALLSIGN", 20);
    std::thread::spawn(move || {
        feed.set_link(true, "");
        feed.set_board(
            Some(BoardRxStatus {
                ts_locked: true,
                net_lock: false,
                frequency_mhz: 435.25,
                bandwidth_mhz: 2.0,
                rssi_db: -40.0,
                gain_db: 56.0,
                ts_mbps: 1.24,
                snr_est_db: 25.0,
                ok_packets: 10,
                bad_packets: 0,
                fec_rate: "1/2".into(),
                gain_mode: "manual".into(),
                error: String::new(),
            }),
            "",
        );
        // odd chunking, like the demodulator's packet batches
        for chunk in ts.chunks(TS * 3 + 5) {
            feed.push_ts(chunk);
        }
    })
    .join()
    .unwrap();
    let mut status = rx.status();
    let s = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let s = status.borrow_and_update().clone();
            if s.ts.locked && s.board.is_some() {
                return s;
            }
            status.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert!(s.connected);
    assert_eq!(s.ts.service_name, "NOCALLSIGN");
    assert_eq!(s.source, "hackrf");
    assert_eq!(s.board.as_ref().unwrap().frequency_mhz, 435.25);
    rx.shutdown().await;
}

#[test]
fn rfc3339_timestamps() {
    use std::time::{Duration, UNIX_EPOCH};
    let at =
        |s: u64, ms: u64| super::rfc3339_utc(UNIX_EPOCH + Duration::from_millis(s * 1000 + ms));
    assert_eq!(at(0, 0), "1970-01-01T00:00:00.000Z");
    assert_eq!(at(951_782_400, 5), "2000-02-29T00:00:00.005Z");
    assert_eq!(at(1_798_766_142, 123), "2027-01-01T01:15:42.123Z");
    assert_eq!(at(4_107_542_399, 999), "2100-02-28T23:59:59.999Z");
}

#[test]
fn config_debug_hides_the_token() {
    let mut cfg = BoardRxConfig::http("SDR1", "http://192.0.2.10:8080/stream.ts");
    cfg.token = Some("secret-pairing-token".into());
    let text = format!("{cfg:?}");
    assert!(!text.contains("secret-pairing-token"), "{text}");
    assert!(text.contains("<redacted>"));
    let mut probe = ProbeConfig::new("http://192.0.2.10:8080/stream.ts");
    probe.token = Some("secret-pairing-token".into());
    assert!(!format!("{probe:?}").contains("secret-pairing-token"));
}

#[test]
fn config_refuses_zero_intervals_and_udp_loops() {
    use std::net::{IpAddr, Ipv4Addr};
    let any = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
    let mut cfg = BoardRxConfig::udp("SDR1", any, 5000);
    assert!(cfg.validate().is_ok());
    cfg.tick_interval = Duration::ZERO;
    assert!(matches!(cfg.validate(), Err(ConfigError::ZeroInterval(_))));

    let mut cfg = BoardRxConfig::udp("SDR1", any, 5000);
    cfg.status_poll_url = Some("http://192.0.2.10/api/status".into());
    cfg.status_poll_interval = Duration::ZERO;
    assert!(matches!(cfg.validate(), Err(ConfigError::ZeroInterval(_))));

    let mut cfg = BoardRxConfig::udp("SDR1", any, 5000);
    cfg.udp_outputs = vec!["127.0.0.1:5001".parse().unwrap()];
    assert!(cfg.validate().is_ok());
    cfg.udp_outputs.push("127.0.0.1:5000".parse().unwrap());
    assert!(matches!(cfg.validate(), Err(ConfigError::FeedbackLoop(_))));
    // another host on the same port is fine
    cfg.udp_outputs = vec!["192.0.2.20:5000".parse().unwrap()];
    assert!(cfg.validate().is_ok());
}

/// A PAT of 50 programs spans two packets: the monitor reassembles it, and the program
/// outputs must still get their single-program PATs.
#[test]
fn program_forward_sends_a_pat_when_the_pat_spans_packets() {
    use programs::ProgramRouter;
    let host: std::net::IpAddr = "127.0.0.1".parse().unwrap();
    let mut router = ProgramRouter::new(
        Some(ProgramForward {
            host,
            base_port: 40_000,
        }),
        Vec::new(),
    );
    let mut monitor = datv_ts::TsMonitor::new();
    let entries: Vec<(u16, u16)> = (1..=50).map(|i| (i, 0x1000 + i)).collect();
    let mut g = TsGen::default();
    let mut sent: Vec<(SocketAddr, Vec<u8>)> = Vec::new();
    for round in 0..3u64 {
        let pat = g.psi(0, &tsgen::pat_section(7, 1, &entries));
        assert!(pat.len() > TS, "the PAT spans packets");
        let now = ms(round * 30);
        let events = monitor.feed(now, &pat);
        if !events.is_empty() {
            router.sync(&monitor.status().programs);
            router.set_pat_ids(monitor.pat_ids());
        }
        let mut send = |a: SocketAddr, d: &[u8]| {
            sent.push((a, d.to_vec()));
            Ok(())
        };
        for p in pat.chunks(TS) {
            router.route_packet(now, p, &mut send);
        }
        router.flush_all(&mut send);
    }
    let to_first: Vec<&[u8]> = sent
        .iter()
        .filter(|(a, _)| *a == SocketAddr::new(host, 40_000))
        .flat_map(|(_, d)| d.chunks(TS))
        .collect();
    assert!(!to_first.is_empty(), "program 1 got no PAT");
    for p in to_first {
        assert_eq!(pid_of(p), 0);
        assert_eq!(p[7], 13, "single-program section_length");
        assert_eq!(u16::from_be_bytes([p[8], p[9]]), 7, "ts id");
        assert_eq!(u16::from_be_bytes([p[13], p[14]]), 1, "service id");
        assert_eq!(
            u16::from_be_bytes([p[15], p[16]]) & 0x1FFF,
            0x1001,
            "PMT PID"
        );
    }
}

/// A PAT section split over two packets (an adaptation field fills most of the first), so
/// no single packet holds it whole.
fn spanning_pat(cc: u8, section: &[u8]) -> Vec<u8> {
    let head = 5; // section bytes in the first packet
    let mut first = vec![0x47, 0x40, 0x00, 0x30 | (cc & 0x0F)];
    let af_len = 184 - 1 - 1 - head; // after the length byte: flags + stuffing
    first.push(af_len as u8);
    first.push(0x00);
    first.resize(4 + 1 + af_len, 0xFF);
    first.push(0x00); // pointer_field
    first.extend_from_slice(&section[..head]);
    assert_eq!(first.len(), TS);
    let mut second = vec![0x47, 0x00, 0x00, 0x10 | ((cc + 1) & 0x0F)];
    second.extend_from_slice(&section[head..]);
    second.resize(TS, 0xFF);
    first.extend(second);
    first
}

/// The same, through the core as a receiver runs it.
#[test]
fn per_program_forwarding_with_a_spanning_pat() {
    let (base, rx0, rx1) = consecutive_pair();
    let mut cfg = BoardRxConfig::http("SDR101", "http://127.0.0.1:1/stream.ts");
    cfg.program_forward = Some(ProgramForward {
        host: "127.0.0.1".parse().unwrap(),
        base_port: base,
    });
    let mut c = core(&cfg);
    let mut g = TsGen::default();
    let programs = [(1u16, 0x1000u16, 0x100u16), (2, 0x1010, 0x200)];
    let pat = tsgen::pat_section(7, 1, &[(1, 0x1000), (2, 0x1010)]);
    let mut t = 0;
    for round in 0..5u8 {
        let mut b = spanning_pat(round * 2, &pat);
        for &(sid, pmt, vid) in &programs {
            b.extend(g.psi(pmt, &tsgen::pmt_section(sid, vid, &[(0x1B, vid)])));
        }
        for _ in 0..10 {
            for &(_, _, vid) in &programs {
                b.extend(g.pes(vid));
            }
        }
        c.ingest_stream(ms(t), &b);
        t += 30;
    }
    c.router
        .flush_all(&mut |a, d| send_on(&c.sock_v4, &c.sock_v6, a, d));
    for (rx, (sid, pmt, _)) in [(&rx0, programs[0]), (&rx1, programs[1])] {
        let pats: Vec<Vec<u8>> = drain(rx)
            .iter()
            .flat_map(|d| d.chunks(TS).map(<[u8]>::to_vec).collect::<Vec<_>>())
            .filter(|p| pid_of(p) == 0)
            .collect();
        assert!(pats.len() >= 4, "program {sid}: {} PATs", pats.len());
        for p in &pats {
            assert_eq!(p[7], 13, "single-program section_length");
            assert_eq!(u16::from_be_bytes([p[8], p[9]]), 7, "ts id");
            assert_eq!(u16::from_be_bytes([p[13], p[14]]), sid);
            assert_eq!(u16::from_be_bytes([p[15], p[16]]) & 0x1FFF, pmt);
        }
    }
}

/// An older single-packet PAT before a newer spanning one in the same datagram: the outputs
/// carry the newer version from then on.
#[test]
fn spanning_pat_newer_than_a_single_packet_pat_wins() {
    let (base, rx0, _rx1) = consecutive_pair();
    let mut cfg = BoardRxConfig::http("SDR101", "http://127.0.0.1:1/stream.ts");
    cfg.program_forward = Some(ProgramForward {
        host: "127.0.0.1".parse().unwrap(),
        base_port: base,
    });
    let mut c = core(&cfg);
    let mut g = TsGen::default();
    let entries = [(1, 0x1000), (2, 0x1010)];
    let mut first = g.psi(0, &tsgen::pat_section(7, 0, &entries));
    first.extend(spanning_pat(1, &tsgen::pat_section(7, 1, &entries)));
    first.extend(g.psi(0x1000, &tsgen::pmt_section(1, 0x100, &[(0x1B, 0x100)])));
    c.ingest_stream(ms(0), &first);
    // what the first datagram routed (its v0 PAT included) goes out now
    c.router
        .flush_all(&mut |a, d| send_on(&c.sock_v4, &c.sock_v6, a, d));
    let _ = drain(&rx0);
    // the newer PAT again: no change for the monitor to report
    let again = spanning_pat(3, &tsgen::pat_section(7, 1, &entries));
    c.ingest_stream(ms(30), &again);
    c.router
        .flush_all(&mut |a, d| send_on(&c.sock_v4, &c.sock_v6, a, d));
    let pats: Vec<Vec<u8>> = drain(&rx0)
        .iter()
        .flat_map(|d| d.chunks(TS).map(<[u8]>::to_vec).collect::<Vec<_>>())
        .filter(|p| pid_of(p) == 0)
        .collect();
    assert!(!pats.is_empty());
    for p in &pats {
        assert_eq!((p[10] >> 1) & 0x1F, 1, "version");
    }
}
