// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! The fake receiver behaves like a receiver: description, status lines, lock, outputs,
//! exit codes.

use std::net::UdpSocket;
use std::process::Command;
use std::time::Duration;

use serde_json::Value;

fn program() -> Command {
    Command::new(env!("CARGO_BIN_EXE_datv-fake-rx"))
}

fn lines(out: &[u8]) -> Vec<Value> {
    String::from_utf8_lossy(out)
        .lines()
        .map(|l| serde_json::from_str(l).expect("a JSON status line"))
        .collect()
}

#[test]
fn describes_itself() {
    let out = program().arg("--describe").output().expect("run");
    assert!(out.status.success());
    let d: Value = serde_json::from_slice(&out.stdout).expect("JSON");
    assert_eq!(d["name"], "datv-fake-rx");
    assert_eq!(d["describe_version"], 1);
    assert_eq!(d["status"]["spectrum"], true);
    let flags: Vec<&str> = d["parameters"]
        .as_array()
        .expect("parameters")
        .iter()
        .filter_map(|p| p["flag"].as_str())
        .collect();
    for f in [
        "--freq",
        "--bw",
        "--standard",
        "--lna",
        "--vga",
        "--udp",
        "--fail-after",
        "--bias-tee",
        "--offset-khz",
        "--ppm",
        "--serial",
        "--ts-out",
    ] {
        assert!(flags.contains(&f), "{f}");
    }
}

#[test]
fn searches_then_locks_with_a_spectrum() {
    let out = program()
        .args([
            "--json",
            "--status-ms",
            "100",
            "--lock-after",
            "0.5",
            "--seconds",
            "1.2",
        ])
        .args(["--freq", "437", "--standard", "t2"])
        .output()
        .expect("run");
    assert_eq!(out.status.code(), Some(0));
    let ls = lines(&out.stdout);
    assert!(ls.len() >= 8, "{} lines", ls.len());
    assert_eq!(ls[0]["ts_locked"], false);
    assert_eq!(ls[0]["standard"], "searching");
    let last = ls.last().expect("a line");
    assert_eq!(last["ts_locked"], true);
    assert_eq!(last["standard"], "DVB-T2");
    assert_eq!(last["frequency_mhz"], 437.0);
    assert!(last["ok_packets"].as_u64().unwrap_or(0) > 0);
    let bins = last["spectrum"]["bins_db"].as_array().expect("bins");
    assert_eq!(bins.len(), 1024);
    // the same fields as datv-hackrf-rx's status
    for f in [
        "source",
        "running",
        "error",
        "bandwidth_mhz",
        "lna_db",
        "vga_db",
        "snr_db",
        "ts_mbps",
        "bad_packets",
    ] {
        assert!(last.get(f).is_some(), "{f}");
    }
}

#[test]
fn a_lost_radio_exits_with_code_1() {
    let out = program()
        .args(["--json", "--status-ms", "100", "--fail-after", "0.5"])
        .output()
        .expect("run");
    assert_eq!(out.status.code(), Some(1));
    let ls = lines(&out.stdout);
    assert_eq!(
        ls.last().expect("a line")["error"],
        "the fake radio was lost"
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("the fake radio was lost"));
}

#[test]
fn sends_ts_over_udp_while_locked() {
    let rx = UdpSocket::bind("127.0.0.1:0").expect("bind");
    rx.set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");
    let addr = rx.local_addr().expect("addr").to_string();
    let child = program()
        .args([
            "--udp",
            &addr,
            "--lock-after",
            "0",
            "--seconds",
            "1",
            "--status-ms",
            "100",
        ])
        .output()
        .expect("run");
    assert!(child.status.success());
    let mut buf = [0u8; 2048];
    let n = rx.recv(&mut buf).expect("a datagram");
    assert_eq!(n, 7 * 188);
    assert!(buf[..n].chunks(188).all(|p| p[0] == 0x47));
}

#[cfg(unix)]
#[test]
fn stops_when_stdin_closes() {
    use std::process::Stdio;
    let mut child = program()
        .args(["--stdin-watch", "--status-ms", "100"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .expect("run");
    std::thread::sleep(Duration::from_millis(300));
    drop(child.stdin.take());
    let t0 = std::time::Instant::now();
    loop {
        if let Some(s) = child.try_wait().expect("wait") {
            assert!(s.success());
            break;
        }
        assert!(t0.elapsed() < Duration::from_secs(10), "still running");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn refuses_negative_or_endless_delays() {
    for (flag, v) in [
        ("--lock-after", "-1"),
        ("--fail-after", "NaN"),
        ("--seconds", "inf"),
    ] {
        let out = program().args([flag, v]).output().expect("run");
        assert_eq!(out.status.code(), Some(2), "{flag} {v}");
    }
}

#[test]
fn locks_dvb_t2_at_1_7_mhz_and_writes_the_ts_file() {
    let dir = std::env::temp_dir().join(format!("datv-fake-rx-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let ts = dir.join("out.ts");
    let out = program()
        .args([
            "--json",
            "--bw",
            "1.7",
            "--lock-after",
            "0",
            "--seconds",
            "0.5",
        ])
        .arg("--ts-out")
        .arg(&ts)
        .output()
        .expect("run");
    assert!(out.status.success());
    let last = lines(&out.stdout).pop().expect("a status line");
    assert_eq!(last["standard"], "DVB-T2");
    let bytes = std::fs::read(&ts).expect("TS file");
    assert!(!bytes.is_empty() && bytes.len().is_multiple_of(188));
    assert!(bytes.chunks(188).all(|p| p[0] == 0x47));
    std::fs::remove_dir_all(&dir).ok();

    let out = program()
        .args(["--bw", "1.7", "--standard", "t", "--seconds", "0.1"])
        .output()
        .expect("run");
    assert_eq!(out.status.code(), Some(1));
}
