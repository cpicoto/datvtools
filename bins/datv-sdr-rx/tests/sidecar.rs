// SPDX-License-Identifier: GPL-3.0-or-later
//! The `datv-sdr-rx` binary and the two-client probe, against a local fake board.

#![allow(clippy::unwrap_used)]

// the fake board and TS generator of the datv-board tests
#[path = "../../../crates/datv-board/tests/common/mod.rs"]
mod common;

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use common::fake_board::{Content, FakeBoard, Opts};
use common::tsgen::TsGen;
use datv_board::rx::{probe_two_clients, ProbeConfig, ProbeVerdict, UNIT_SIZE};
use serde_json::Value;

fn ms(v: u64) -> Duration {
    Duration::from_millis(v)
}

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

fn quick_probe(url: &str) -> ProbeConfig {
    let mut p = ProbeConfig::new(url);
    p.warmup = ms(500);
    p.overlap = ms(1000);
    p
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_board_with_two_clients() {
    let board = FakeBoard::start(Opts::new(station_loop("TWO"))).await;
    let r = probe_two_clients(quick_probe(&board.url())).await.unwrap();
    assert_eq!(r.verdict, ProbeVerdict::BothReceive, "{r:#?}");
    assert!(r.first.looks_like_ts && r.second.looks_like_ts);
    assert!(r.summary().contains("two /stream.ts clients"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_board_that_refuses_the_second() {
    let mut opts = Opts::new(station_loop("ONE"));
    opts.max_clients = Some(1);
    let board = FakeBoard::start(opts).await;
    let r = probe_two_clients(quick_probe(&board.url())).await.unwrap();
    assert_eq!(r.verdict, ProbeVerdict::SecondRefused, "{r:#?}");
    assert_eq!(r.second.http_status, Some(503));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_board_that_kicks_the_first() {
    let mut opts = Opts::new(station_loop("NEW"));
    opts.kick_old = true;
    let board = FakeBoard::start(opts).await;
    let r = probe_two_clients(quick_probe(&board.url())).await.unwrap();
    assert_eq!(r.verdict, ProbeVerdict::FirstDropped, "{r:#?}");
    assert!(r.first.closed_by_board);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_without_signal_is_inconclusive() {
    let board = FakeBoard::start(Opts::new(Content::Once {
        bytes: Vec::new(),
        chunk: 1,
        interval: Duration::ZERO,
    }))
    .await;
    let r = probe_two_clients(quick_probe(&board.url())).await.unwrap();
    assert_eq!(r.verdict, ProbeVerdict::NoDataOnFirst, "{r:#?}");
}

struct Child(std::process::Child);
impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_serves_status_forwards_udp_and_shuts_down() {
    let board = FakeBoard::start(Opts::new(station_loop("N0CALL"))).await;
    let sink = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut child = Child(
        Command::new(env!("CARGO_BIN_EXE_datv-sdr-rx"))
            .args([
                "--board-id",
                "SDR105",
                "--url",
                &board.url(),
                "--status-listen",
                "127.0.0.1:0",
                "--udp-out",
                &sink.local_addr().unwrap().to_string(),
                "--status-poll",
                "off",
            ])
            .env("DATV_SDR_TOKEN", "tok123")
            .env_remove("RUST_LOG")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let stdout = child.0.stdout.take().unwrap();
    let (line_tx, line_rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if line_tx.send(line).is_err() {
                break;
            }
        }
    });
    let first: Value =
        serde_json::from_str(&line_rx.recv_timeout(Duration::from_secs(10)).unwrap()).unwrap();
    assert_eq!(first["event"], "listening");
    let status_url = first["status_url"].as_str().unwrap().to_owned();
    let base = status_url.trim_end_matches("/status").to_owned();

    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let v: Value = match http.get(&status_url).send().await {
            Ok(r) => serde_json::from_str(&r.text().await.unwrap()).unwrap(),
            Err(_) => Value::Null,
        };
        if v["locked"] == true && v["service_name"] == "N0CALL" {
            assert_eq!(v["board_id"], "SDR105");
            break;
        }
        assert!(Instant::now() < deadline, "sidecar never locked: {v:#}");
        tokio::time::sleep(ms(100)).await;
    }
    let mut buf = vec![0u8; 4096];
    let n = tokio::time::timeout(Duration::from_secs(2), sink.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert!(n > 0 && n % 188 == 0 && n <= UNIT_SIZE && buf[0] == 0x47);
    assert!(board
        .counters
        .auth_seen
        .lock()
        .unwrap()
        .iter()
        .any(|a| a == "Bearer tok123"));
    let h = http.get(format!("{base}/health")).send().await.unwrap();
    assert_eq!(h.status(), 200);

    let r = http.post(format!("{base}/shutdown")).send().await.unwrap();
    assert_eq!(r.status(), 202);
    let deadline = Instant::now() + Duration::from_secs(5);
    let code = loop {
        if let Some(c) = child.0.try_wait().unwrap() {
            break c;
        }
        assert!(Instant::now() < deadline, "sidecar did not exit");
        tokio::time::sleep(ms(50)).await;
    };
    assert!(code.success());
    // the reader thread may forward the last line after the child has exited
    let mut rest = Vec::new();
    while !rest.iter().any(|l: &String| l.contains("\"stopped\"")) {
        match line_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(l) => rest.push(l),
            Err(_) => panic!("no \"stopped\" line: {rest:?}"),
        }
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while board.active() != 0 {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(ms(20)).await;
    }
}

#[test]
fn sidecar_refuses_a_non_loopback_status_address() {
    let out = Command::new(env!("CARGO_BIN_EXE_datv-sdr-rx"))
        .args([
            "--url",
            "http://127.0.0.1:9/stream.ts",
            "--status-listen",
            "0.0.0.0:0",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not a loopback address"));
}

#[test]
fn sidecar_reports_its_input_and_outputs() {
    // a closed port as the board: the sidecar starts and reports the input and outputs it was
    // given. (Exits through --exit-on-stdin-eof.)
    let mut child = Child(
        Command::new(env!("CARGO_BIN_EXE_datv-sdr-rx"))
            .args([
                "--board-id",
                "SDR107",
                "--url",
                "http://127.0.0.1:9/stream.ts",
            ])
            .args(["--udp-out", "127.0.0.1:5999"])
            .args(["--status-listen", "127.0.0.1:0", "--exit-on-stdin-eof"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut lines = BufReader::new(child.0.stdout.take().unwrap()).lines();
    let first: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
    let url = first["status_url"].as_str().unwrap().to_owned();
    // plain blocking HTTP/1.0 GET, no client library needed
    let addr = url
        .trim_start_matches("http://")
        .trim_end_matches("/status")
        .to_owned();
    let mut s = std::net::TcpStream::connect(&addr).unwrap();
    use std::io::{Read, Write};
    s.write_all(b"GET /status HTTP/1.0\r\nHost: x\r\n\r\n")
        .unwrap();
    let mut resp = String::new();
    s.read_to_string(&mut resp).unwrap();
    let body = resp.split("\r\n\r\n").nth(1).unwrap();
    let v: Value = serde_json::from_str(body).unwrap();
    assert_eq!(v["input"], "http://127.0.0.1:9/stream.ts");
    assert_eq!(v["source"], "board_daemon");
    assert_eq!(v["outputs"][0]["addr"], "127.0.0.1:5999");
    drop(child.0.stdin.take()); // EOF -> exit
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(c) = child.0.try_wait().unwrap() {
            assert!(c.success());
            break;
        }
        assert!(Instant::now() < deadline, "no exit on stdin EOF");
        std::thread::sleep(ms(50));
    }
}
