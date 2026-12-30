// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! The program from the command line, with a simulated radio.

#[path = "../../../crates/datv-pluto/tests/common/fake_iiod.rs"]
mod fake_iiod;
#[path = "../../../crates/datv-hackrf/tests/common/mod.rs"]
mod synth;

use std::process::{Command, Output};

use fake_iiod::{FakePluto, RATE};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_datv-pluto-rx"))
        .args(args)
        .output()
        .expect("run datv-pluto-rx")
}

/// A radio that hears a 1 MHz DVB-T channel on 435.25 MHz. The samples are made before the
/// program starts, whose time is limited.
fn radio() -> FakePluto {
    let radio = synth::Radio {
        // what the simulated radio makes of 4571429
        rate: 4_571_428.0,
        ..synth::Radio::default()
    };
    let part = synth::Part {
        channel: &synth::dvbt(1.0, 1.6, "SERVICE"),
        offset_hz: 0.0,
        snr_db: 15.0,
        at: 0.0,
    };
    let iq: Vec<i16> = synth::capture(radio, &[part], 1.6)
        .into_iter()
        .map(|v| i16::from(v) * 16)
        .collect();
    FakePluto::start(Box::new(move |rate, tuning| {
        assert_eq!((rate, tuning), (radio.rate, 435.25e6));
        iq.clone()
    }))
}

/// Receives, records and prints the status that docs/STATUS.md describes; the recording decodes
/// too.
#[test]
fn receives_and_records() {
    let dir = tempfile::tempdir().expect("tmp");
    let path = |n: &str| dir.path().join(n).to_str().expect("utf-8").to_owned();
    let (cap, ts, ts2) = (path("cap.cs8"), path("a.ts"), path("b.ts"));
    let radio = radio();
    let host = radio.host();
    let out = run(&[
        "--host",
        &host,
        "--bw",
        "1",
        "--json",
        "--seconds",
        "8",
        "--ts-out",
        &ts,
        "--record",
        &cap,
    ]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let text = String::from_utf8_lossy(&out.stdout);
    // not the last line: the simulated channel starts over every 1.6 s, and the lock with it
    let last: serde_json::Value = text
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).expect("JSON"))
        .rfind(|s| s["ts_locked"] == true)
        .unwrap_or_else(|| panic!("never locked: {err}"));
    assert_eq!(last["status_version"], 1);
    assert_eq!(last["standard"], "DVB-T");
    assert_eq!(last["source"], format!("Pluto+ (Z7010-AD9361) at {host}"));
    let h = &last["hardware"];
    assert_eq!((&h["input"], &h["gain_db"]), (&1.into(), &71.0.into()));
    assert_eq!(h["radio_rate"], 4_571_429.0);
    assert_eq!(h["dropped_transfers"], 0);
    // the rate it had, which the simulated radio rounds down
    assert_eq!(radio.value(RATE), "6857142");

    let out = run(&["--iq-file", &cap, "--bw", "1", "--ts-out", &ts2]);
    assert!(out.status.success());
    for ts in [ts, ts2] {
        let packets = std::fs::read(&ts).expect("ts");
        assert!(packets.windows(7).any(|w| w == b"SERVICE"), "{ts}");
    }
}

#[test]
fn lists_the_radio() {
    let radio = radio();
    let out = run(&["--list", "--json", "--host", &radio.host()]);
    let d: serde_json::Value = serde_json::from_slice(&out.stdout).expect("JSON");
    assert_eq!(d["name"], "Pluto+ (Z7010-AD9361)");
    assert_eq!(d["bus"], radio.host());
}

/// Without a radio: exit code 3, and the reason; `--list` finds none.
#[test]
fn no_radio() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let host = l.local_addr().expect("address").to_string();
    drop(l);
    let out = run(&["--host", &host]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(3), "{err}");
    assert!(err.contains("no Pluto at"), "{err}");
    let out = run(&["--list", "--host", &host]);
    assert!(out.status.success() && out.stdout.is_empty());
}

/// Settings that are refused leave an earlier recording alone.
#[test]
fn refusals() {
    let dir = tempfile::tempdir().expect("tmp");
    let ts = dir.path().join("keep.ts");
    std::fs::write(&ts, "kept").expect("write");
    let ts = ts.to_str().expect("utf-8");
    let iq = dir.path().join("iq.cs8");
    std::fs::write(&iq, [0; 64]).expect("write");
    let iq = iq.to_str().expect("utf-8");
    for (args, code, reason) in [
        (&["--bw", "9"][..], 1, "no channel"),
        (&["--bw", "0.032"], 1, "no channel"),
        (&["--bw", "1.7", "--standard", "t"], 1, "1.7 MHz"),
        (&["--freq", "28"], 1, "range"),
        (&["--gain", "90"], 1, "gain"),
        (&["--offset-khz", "-9000"], 1, "tuning offset"),
        (&["--input", "3"], 2, "--input"),
        (&["--auto", "--record", "x.cs8"], 2, "--record"),
        (&["--auto", "--iq-file", iq, "--bw", "9"], 1, "no channel"),
        (&["--iq-file", "missing.cs8"], 1, "cannot read"),
    ] {
        let out = run(&[args, &["--ts-out", ts]].concat());
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(code), "{args:?}: {err}");
        assert!(err.contains(reason), "{args:?}: {err}");
        assert_eq!(std::fs::read(ts).expect("read"), b"kept", "{args:?}");
    }
}
