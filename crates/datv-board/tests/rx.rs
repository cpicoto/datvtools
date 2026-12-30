// SPDX-License-Identifier: GPL-3.0-or-later
//! BoardRx against a local fake board (real loopback sockets, real time).

#![allow(clippy::unwrap_used)]

mod common;

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use common::fake_board::{Content, FakeBoard, Opts};
use common::tsgen::{TsGen, TS};
use datv_board::rx::{status_api, BoardRx, BoardRxConfig, RxStatus, UNIT_SIZE};
use serde_json::Value;
use tokio::net::UdpSocket;
use tokio::sync::watch;

fn ms(v: u64) -> Duration {
    Duration::from_millis(v)
}

/// Endless station stream: PSI + 30 video packets, repeated.
fn station_loop(name: &str) -> Content {
    let mut g = TsGen::default();
    let mut bytes = Vec::new();
    for _ in 0..4 {
        bytes.extend(g.station(name, 30));
    }
    Content::Loop {
        bytes,
        chunk: UNIT_SIZE,
        interval: ms(2),
    }
}

fn test_cfg(url: &str) -> BoardRxConfig {
    let mut c = BoardRxConfig::http("SDR101", url);
    c.reconnect_delay = ms(100);
    c
}

async fn wait_for(
    rx: &mut watch::Receiver<RxStatus>,
    timeout: Duration,
    what: &str,
    f: impl Fn(&RxStatus) -> bool,
) -> RxStatus {
    let r = tokio::time::timeout(timeout, async {
        loop {
            {
                let s = rx.borrow_and_update();
                if f(&s) {
                    return s.clone();
                }
            }
            if rx.changed().await.is_err() {
                panic!("status channel closed while waiting for {what}");
            }
        }
    })
    .await;
    match r {
        Ok(s) => s,
        Err(_) => panic!("timed out waiting for {what}: {:#?}", rx.borrow()),
    }
}

fn http() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lock_and_name_via_status_endpoint() {
    let board = FakeBoard::start(Opts::new(station_loop("N0CALL"))).await;
    let rx = BoardRx::start(test_cfg(&board.url())).await.unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = status_api::router(rx.status(), None);
    let server = tokio::spawn(async move { axum::serve(listener, app).await });

    let client = http();
    let deadline = Instant::now() + Duration::from_secs(5);
    let status: Value = loop {
        let v: Value = client
            .get(format!("http://{addr}/status"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .map(|t| serde_json::from_str(&t).unwrap())
            .unwrap();
        if v["locked"] == true
            && v["service_name"] == "N0CALL"
            && v["bitrate_kbps"].as_f64() > Some(0.0)
        {
            break v;
        }
        assert!(Instant::now() < deadline, "no lock: {v:#}");
        tokio::time::sleep(ms(100)).await;
    };
    assert_eq!(status["board_id"], "SDR101");
    assert_eq!(status["connected"], true);
    assert_eq!(status["provider_name"], "N0CALL-TX");
    assert_eq!(status["stream_error"], "");
    assert!(status["stats"]["total_packets"].as_u64().unwrap() > 0);
    assert_eq!(status["video_codec"], "H.264");

    let h = client
        .get(format!("http://{addr}/health"))
        .send()
        .await
        .unwrap();
    assert_eq!(h.status(), 200);
    let h: Value = serde_json::from_str(&h.text().await.unwrap()).unwrap();
    assert_eq!(h["locked"], true);
    // no shutdown sender configured
    let r = client
        .post(format!("http://{addr}/shutdown"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);

    assert_eq!(board.connections(), 1, "exactly one reader per board");
    rx.shutdown().await;
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconnects_after_the_board_drops_the_connection() {
    let mut opts = Opts::new(station_loop("N0CALL"));
    opts.drop_after = Some(40 * UNIT_SIZE);
    let board = FakeBoard::start(opts).await;
    let rx = BoardRx::start(test_cfg(&board.url())).await.unwrap();
    let mut st = rx.status();
    let mut events = rx.subscribe_events();
    let s = wait_for(&mut st, Duration::from_secs(10), "3 reconnects", |s| {
        s.reconnects >= 3 && s.connected && s.ts.locked
    })
    .await;
    assert!(board.connections() >= 4);
    assert!(s.bytes_in >= 3 * 40 * UNIT_SIZE as u64);
    assert_eq!(s.ts.service_name, "N0CALL");
    // 100 ms reconnect delay < 1500 ms lock timeout: the lock session survives the reconnects
    assert_eq!(s.ts.lock_generation, 1);
    let mut locks = 0;
    while let Ok(e) = events.try_recv() {
        if matches!(e, datv_ts::TsEvent::Locked { .. }) {
            locks += 1;
        }
        assert!(!matches!(e, datv_ts::TsEvent::Unlocked { .. }));
    }
    assert!(locks <= 1);
    rx.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stream_error_texts() {
    // 401 -> pairing text, token sent as Bearer
    let mut opts = Opts::new(station_loop("X"));
    opts.token = Some("secret".into());
    let board = FakeBoard::start(opts).await;
    let rx = BoardRx::start(test_cfg(&board.url())).await.unwrap();
    let mut st = rx.status();
    wait_for(&mut st, Duration::from_secs(5), "pairing error", |s| {
        s.stream_error == "stream.ts: the board needs pairing" && !s.connected
    })
    .await;
    rx.shutdown().await;

    let mut cfg = test_cfg(&board.url());
    cfg.token = Some("secret".into());
    let rx = BoardRx::start(cfg).await.unwrap();
    let mut st = rx.status();
    wait_for(&mut st, Duration::from_secs(5), "lock with token", |s| {
        s.ts.locked
    })
    .await;
    assert!(board
        .counters
        .auth_seen
        .lock()
        .unwrap()
        .iter()
        .any(|a| a == "Bearer secret"));
    rx.shutdown().await;

    // 404 on the repeater output -> the firmware text
    let mut opts = Opts::new(station_loop("X"));
    opts.stream_status = 404;
    let board = FakeBoard::start(opts).await;
    let mut cfg = test_cfg(&board.url());
    cfg.input = datv_board::rx::RxInput::Http {
        url: board.url(),
        not_found_message: Some(datv_board::rx::REPEATER_NOT_FOUND_TEXT.into()),
    };
    let rx = BoardRx::start(cfg).await.unwrap();
    let mut st = rx.status();
    wait_for(&mut st, Duration::from_secs(5), "404 text", |s| {
        s.stream_error == datv_board::rx::REPEATER_NOT_FOUND_TEXT
    })
    .await;
    rx.shutdown().await;

    // nothing listening -> "stream.ts: <error>"
    let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/stream.ts", dead.local_addr().unwrap());
    drop(dead);
    let rx = BoardRx::start(test_cfg(&url)).await.unwrap();
    let mut st = rx.status();
    wait_for(&mut st, Duration::from_secs(5), "connect error", |s| {
        s.stream_error.starts_with("stream.ts: ") && s.reconnects >= 1
    })
    .await;
    rx.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn silent_board_is_reconnected_after_idle_timeout() {
    let mut g = TsGen::default();
    let opts = Opts::new(Content::Once {
        bytes: g.station("IDLE", 10),
        chunk: UNIT_SIZE,
        interval: Duration::ZERO,
    });
    let board = FakeBoard::start(opts).await;
    let mut cfg = test_cfg(&board.url());
    cfg.read_idle_timeout = Some(ms(300));
    let rx = BoardRx::start(cfg).await.unwrap();
    let mut st = rx.status();
    wait_for(&mut st, Duration::from_secs(5), "idle reconnect", |s| {
        s.reconnects >= 1 && board.connections() >= 2
    })
    .await;
    rx.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn udp_forwarding_is_byte_exact_in_seven_packet_datagrams() {
    let mut g = TsGen::default();
    let mut content = g.station("FWD", 0);
    for _ in 0..1500 {
        content.extend(g.pes(0x100));
    }
    // odd write sizes: the reader must re-frame them
    let board = FakeBoard::start(Opts::new(Content::Once {
        bytes: content.clone(),
        chunk: 1000,
        interval: ms(1),
    }))
    .await;
    let sink_a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let sink_b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut cfg = test_cfg(&board.url());
    cfg.udp_outputs = vec![sink_a.local_addr().unwrap(), sink_b.local_addr().unwrap()];
    let rx = BoardRx::start(cfg).await.unwrap();

    // read both sinks at the same time (a sink read later would overflow its socket buffer)
    let collect = |sink: UdpSocket, len: usize| async move {
        let mut got = Vec::new();
        let mut sizes = Vec::new();
        let mut buf = vec![0u8; 65536];
        while got.len() < len {
            let n = tokio::time::timeout(Duration::from_secs(5), sink.recv(&mut buf))
                .await
                .expect("datagrams stopped")
                .unwrap();
            sizes.push(n);
            got.extend_from_slice(&buf[..n]);
        }
        (got, sizes)
    };
    let (a, b) = tokio::join!(
        collect(sink_a, content.len()),
        collect(sink_b, content.len())
    );
    for (got, sizes) in [a, b] {
        assert_eq!(got.len(), content.len());
        assert!(got == content, "forwarded bytes differ from the board's");
        assert!(
            sizes
                .iter()
                .all(|&n| n > 0 && n % TS == 0 && n <= UNIT_SIZE),
            "{sizes:?}"
        );
        // Like the C#, each read hands over the whole packets it completed right away (no waiting
        // for a full 7-packet unit), so with 1000-byte writes many datagrams are shorter than 1316.
    }
    let mut st = rx.status();
    let len = content.len() as u64;
    let s = wait_for(&mut st, Duration::from_secs(2), "output counters", |s| {
        s.outputs.iter().all(|o| o.bytes == len)
    })
    .await;
    assert_eq!(s.outputs.len(), 2);
    assert_eq!(s.outputs[0].dropped, 0);
    rx.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_consumers_never_stall_the_reader() {
    // ~40 Mbit/s of TS
    let board = FakeBoard::start(Opts::new(Content::Loop {
        bytes: {
            let mut g = TsGen::default();
            let mut b = g.station("FAST", 200);
            b.truncate(b.len() / TS * TS);
            b
        },
        chunk: 8 * UNIT_SIZE,
        interval: ms(2),
    }))
    .await;

    let fast = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    // a consumer that never reads, with a tiny receive buffer
    let slow = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None).unwrap();
    slow.set_recv_buffer_size(4096).unwrap();
    slow.bind(
        &"127.0.0.1:0"
            .parse::<std::net::SocketAddr>()
            .unwrap()
            .into(),
    )
    .unwrap();
    let slow_addr = slow.local_addr().unwrap().as_socket().unwrap();
    // and one that is not there at all
    let gone = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let gone_addr = gone.local_addr().unwrap();
    drop(gone);

    let mut cfg = test_cfg(&board.url());
    cfg.udp_outputs = vec![slow_addr, gone_addr, fast.local_addr().unwrap()];
    let rx = BoardRx::start(cfg).await.unwrap();
    let mut ts_sub = rx.subscribe_ts(); // never read until the end
    let _ev_sub = rx.subscribe_events(); // never read

    let mut st = rx.status();
    wait_for(&mut st, Duration::from_secs(5), "lock", |s| s.ts.locked).await;
    let start_bytes = st.borrow().bytes_in;
    let t0 = Instant::now();
    let mut fast_bytes = 0usize;
    let mut buf = vec![0u8; 65536];
    while t0.elapsed() < Duration::from_secs(2) {
        if let Ok(Ok(n)) = tokio::time::timeout(ms(200), fast.recv(&mut buf)).await {
            fast_bytes += n;
        }
    }
    let s = st.borrow().clone();
    let read = s.bytes_in - start_bytes;
    // Thresholds leave room for slow CI runners (Windows debug builds read ~0.7 MB/s here);
    // a stalled reader would read next to nothing.
    assert!(read > 500_000, "reader slowed down: {read} bytes in 2 s");
    assert!(fast_bytes > 500_000, "fast consumer starved: {fast_bytes}");
    assert!(s.ts.locked);
    // status keeps updating
    let before = s.updated.clone();
    tokio::time::sleep(ms(700)).await;
    assert_ne!(st.borrow().updated, before);
    // the unread in-process subscriber lagged instead of blocking
    assert!(matches!(
        ts_sub.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_))
    ));
    rx.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_is_clean() {
    let board = FakeBoard::start(Opts::new(station_loop("BYE"))).await;
    let rx = BoardRx::start(test_cfg(&board.url())).await.unwrap();
    let mut st = rx.status();
    wait_for(&mut st, Duration::from_secs(5), "connected", |s| {
        s.connected
    })
    .await;
    assert_eq!(board.active(), 1);
    let t0 = Instant::now();
    rx.shutdown().await;
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "shutdown took {:?}",
        t0.elapsed()
    );
    let s = st.borrow().clone();
    assert!(!s.running && !s.connected);
    // the board sees the connection go away
    let deadline = Instant::now() + Duration::from_secs(3);
    while board.active() != 0 {
        assert!(Instant::now() < deadline, "board connection still open");
        tokio::time::sleep(ms(20)).await;
    }
    let sent = board.counters.bytes_sent.load(Ordering::SeqCst);
    tokio::time::sleep(ms(300)).await;
    assert_eq!(board.connections(), 1, "no reconnect after shutdown");
    assert_eq!(board.counters.bytes_sent.load(Ordering::SeqCst), sent);

    // UDP input: the port is free again after shutdown
    let probe = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let rx = BoardRx::start(BoardRxConfig::udp(
        "SDR102",
        "127.0.0.1".parse().unwrap(),
        port,
    ))
    .await
    .unwrap();
    let sender = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut g = TsGen::default();
    let ts = g.station("UDPCALL", 4);
    let mut st = rx.status();
    for d in ts.chunks(UNIT_SIZE) {
        sender.send_to(d, ("127.0.0.1", port)).unwrap();
    }
    let s = wait_for(&mut st, Duration::from_secs(5), "udp lock", |s| {
        s.ts.service_name == "UDPCALL"
    })
    .await;
    assert!(s.connected);
    rx.shutdown().await;
    std::net::UdpSocket::bind(("127.0.0.1", port)).expect("UDP port released");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn polls_the_rx_daemon_status() {
    let mut opts = Opts::new(station_loop("POLL"));
    opts.api_status = Some(
        r#"{"ts_locked":true,"net_lock":false,"freq_hz":435250000,"bw_hz":2000000,"rssi_db":-55.5,"gain_db":42,"ts_mbps":2.2,"snr_est_db":12.5,"ok_pkts":100,"bad_pkts":1,"fec_rate":"2/3","gain_mode":"slow_attack","error":""}"#
            .into(),
    );
    let board = FakeBoard::start(opts).await;
    let mut cfg = test_cfg(&board.url());
    cfg.status_poll_url = Some(board.status_url());
    cfg.status_poll_interval = ms(100);
    let rx = BoardRx::start(cfg).await.unwrap();
    let mut st = rx.status();
    let s = wait_for(&mut st, Duration::from_secs(5), "board status", |s| {
        s.board.is_some()
    })
    .await;
    let b = s.board.unwrap();
    assert_eq!(b.rssi_db, -55.5);
    assert!((b.frequency_mhz - 435.25).abs() < 1e-9);
    assert_eq!(b.snr_est_db, 12.5);
    rx.shutdown().await;

    // pairing needed
    let mut opts = Opts::new(station_loop("POLL"));
    opts.token = Some("t".into());
    let board = FakeBoard::start(opts).await;
    let mut cfg = test_cfg(&board.url());
    cfg.status_poll_url = Some(board.status_url());
    cfg.status_poll_interval = ms(100);
    let rx = BoardRx::start(cfg).await.unwrap();
    let mut st = rx.status();
    wait_for(&mut st, Duration::from_secs(5), "pairing", |s| {
        s.board_error == datv_board::rx::NEEDS_PAIRING
    })
    .await;
    rx.shutdown().await;
}
