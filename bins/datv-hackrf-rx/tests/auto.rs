// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! `--auto` from the command line, on a synthetic recording.

#[path = "../../../crates/datv-hackrf/tests/common/mod.rs"]
mod common;

use std::process::Command;

fn program() -> Command {
    Command::new(env!("CARGO_BIN_EXE_datv-hackrf-rx"))
}

/// A 125 kHz DVB-T2 channel 4 kHz off, in a recording made with `--bw 0.25`.
#[test]
fn finds_and_decodes_a_narrow_channel() {
    let dir = tempfile::tempdir().expect("tmp");
    let (cap, ts) = (dir.path().join("cap.cs8"), dir.path().join("out.ts"));
    let channel = common::dvbt2(0.125, 3.0);
    let radio = common::Radio {
        rate: 64_000_000.0 / 7.0,
        dc: 4.0,
        ..common::Radio::default()
    };
    let part = common::Part {
        channel: &channel,
        offset_hz: -1.746e6,
        snr_db: 15.0,
        at: 0.0,
    };
    let iq = common::capture(radio, &[part], 3.0);
    let bytes: Vec<u8> = iq.iter().map(|&v| v as u8).collect();
    std::fs::write(&cap, bytes).expect("write");
    let out = program()
        .args(["--auto", "--freq", "1265", "--bw", "0.25", "--json"])
        .arg("--iq-file")
        .arg(&cap)
        .arg("--ts-out")
        .arg(&ts)
        .output()
        .expect("run datv-hackrf-rx");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let last = String::from_utf8_lossy(&out.stdout);
    let last: serde_json::Value =
        serde_json::from_str(last.lines().last().expect("a status line")).expect("JSON");
    assert_eq!(last["ts_locked"], true, "{err}");
    assert_eq!(last["standard"], "DVB-T2");
    assert_eq!(last["bandwidth_mhz"], 0.125);
    let near = |v: &serde_json::Value| (v.as_f64().expect("number") - 1265.004).abs() < 0.002;
    assert_eq!(last["frequency_mhz"], 1265.0);
    // the array the status documents
    let signals = last["signals"].as_array().expect("signals");
    assert_eq!(signals.len(), 1, "{signals:?}");
    let s = &signals[0];
    assert!(near(&s["centre_mhz"]), "{s}");
    assert!((s["occupied_mhz"].as_f64().expect("number") - 0.1189).abs() < 0.004);
    assert!((s["level_db"].as_f64().expect("number") - 15.0).abs() < 2.0);
    assert_eq!(
        s["candidates"][0],
        serde_json::json!({"bandwidth_mhz": 0.125, "standards": ["DVB-T", "DVB-T2"]})
    );
    let packets = std::fs::read(&ts).expect("ts");
    assert!(packets.len() / 188 > 60 && packets[0] == 0x47);
    assert_eq!(last["ok_packets"], packets.len() / 188);
}

/// A recording across retunes would be useless: refused before anything is opened.
#[test]
fn does_not_record() {
    let out = program()
        .args(["--auto", "--record", "x.cs8"])
        .output()
        .expect("run datv-hackrf-rx");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--record"));
}

/// The spectrum holds the frequencies asked for, whether something is decoded or not.
#[test]
fn shows_the_view_asked_for() {
    let dir = tempfile::tempdir().expect("tmp");
    let cap = dir.path().join("cap.cs8");
    let channel = common::dvbt(2.0, 1.2, "VIEW");
    let radio = common::Radio {
        rate: 64_000_000.0 / 7.0,
        dc: 4.0,
        ..common::Radio::default()
    };
    let part = common::Part {
        channel: &channel,
        offset_hz: -1.75e6,
        snr_db: 15.0,
        at: 0.0,
    };
    let iq = common::capture(radio, &[part], 1.2);
    let bytes: Vec<u8> = iq.iter().map(|&v| v as u8).collect();
    std::fs::write(&cap, bytes).expect("write");
    // (--bw is how the recording was made)
    for mode in [&["--bw", "2", "--auto"][..], &["--bw", "2"][..]] {
        for (freq, locked) in [("437.75", true), ("437.25", false)] {
            let out = program()
                .args(mode)
                .args(["--freq", freq, "--json"])
                .args(["--view-from", "436.5", "--view-to", "439"])
                .arg("--offset-khz")
                .arg(if locked { "1750" } else { "2250" })
                .arg("--iq-file")
                .arg(&cap)
                .output()
                .expect("run datv-hackrf-rx");
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{err}");
            let text = String::from_utf8_lossy(&out.stdout);
            let last: serde_json::Value =
                serde_json::from_str(text.lines().last().expect("a status line")).expect("JSON");
            assert_eq!(last["ts_locked"], locked, "{mode:?} {freq}: {err}");
            let s = &last["spectrum"];
            let f = |k: &str| s[k].as_f64().expect("number");
            assert!(
                (f("center_mhz") - 437.75).abs() < 0.01,
                "{}",
                f("center_mhz")
            );
            assert!((f("span_mhz") - 2.5).abs() < 0.02, "{}", f("span_mhz"));
            assert!(s["bins_db"].as_array().expect("bins").len() >= 1024);
        }
    }
}

/// Half a view, and one without the channel in it.
#[test]
fn refuses_a_useless_view() {
    let out = program()
        .args(["--view-from", "430"])
        .output()
        .expect("run datv-hackrf-rx");
    assert_eq!(out.status.code(), Some(2));
    let out = program()
        .args(["--freq", "437.75", "--auto"])
        .args(["--view-from", "430", "--view-to", "436"])
        .output()
        .expect("run datv-hackrf-rx");
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("does not have the frequency"), "{err}");
}
