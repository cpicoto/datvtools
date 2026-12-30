// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! Analogue television in generated recordings. No radio needed.

use std::process::{Command, Output};

use datv_atv::gen::{at_rate, cs8, Noise, TestSignal};
use datv_atv::System;

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_datv-hackrf-rx"))
        .args(args)
        .output()
        .expect("run datv-hackrf-rx")
}

#[test]
fn receives_fm_atv() {
    let dir = tempfile::tempdir().expect("tmp");
    let path = |n: &str| dir.path().join(n).to_str().expect("utf-8").to_owned();
    let (cap, ts, again) = (path("cap.cs8"), path("out.ts"), path("again.cs8"));
    let signal = TestSignal {
        offset_mhz: 0.2,
        ..TestSignal::new(System::Ntsc)
    };
    std::fs::write(&cap, signal.cs8(0.6)).expect("write");
    let out = run(&[
        "--standard",
        "fm",
        "--freq",
        "1255",
        "--iq-file",
        &cap,
        "--ts-out",
        &ts,
        "--record",
        &again,
        "--json",
        "--status-ms",
        "100",
    ]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    // the recording holds what was received
    assert!(std::fs::read(&again).expect("read") == std::fs::read(&cap).expect("read"));

    let lines = String::from_utf8(out.stdout).expect("utf-8");
    let last: serde_json::Value =
        serde_json::from_str(lines.lines().last().expect("a status")).expect("JSON");
    assert_eq!(last["standard"], "FM-ATV", "{last}");
    assert_eq!(last["ts_locked"], true);
    assert_eq!(last["bandwidth_mhz"], 17.0);
    assert_eq!(last["radio_rate"], 20e6);
    assert_eq!(last["bad_packets"], 0);
    let tps = last["tps"].as_str().expect("tps");
    assert!(tps.contains("NTSC") && tps.contains("6.5 MHz"), "{tps}");
    let off = last["cfo_hz"].as_f64().expect("cfo_hz");
    assert!((off - 200e3).abs() < 50e3, "{off}");
    let atv = &last["hardware"]["atv"];
    assert_eq!(atv["sound_mhz"], 6.5);
    assert!((atv["deviation_mhz"].as_f64().expect("deviation") - 5.0).abs() < 0.2);

    let ts = std::fs::read(&ts).expect("read");
    assert_eq!(ts.len() % 188, 0);
    assert_eq!(last["ok_packets"], ts.len() / 188);
    // about 0.4 s of 10 Mbit/s
    assert!(ts.len() > 400_000, "{}", ts.len());
}

#[test]
fn flags_that_do_not_go_together_are_refused() {
    for args in [
        &["--atv-sound", "6.0"][..],
        &["--standard", "am", "--bw", "6"],
        &["--standard", "t2", "--auto", "--atv-sound", "6.0"],
        &["--standard", "t", "--atv-kbps", "8000"],
        &["--standard", "fm", "--atv-sound", "12"],
        &["--standard", "fm", "--atv-kbps", "50000"],
    ] {
        let out = run(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
    }
    // a width that is no FM-ATV channel ends it before a radio is looked for
    let out = run(&["--standard", "fm", "--bw", "2"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("FM-ATV"));
}

/// The status lines of a run on `cap`, and its transport stream.
fn received(cap: &[u8], args: &[&str]) -> (Vec<serde_json::Value>, Vec<u8>) {
    let dir = tempfile::tempdir().expect("tmp");
    let path = |n: &str| dir.path().join(n).to_str().expect("utf-8").to_owned();
    let (iq, ts) = (path("cap.cs8"), path("out.ts"));
    std::fs::write(&iq, cap).expect("write");
    let files = ["--iq-file", &iq, "--ts-out", &ts, "--json"];
    let out = run(&[&files[..], &["--status-ms", "100"], args].concat());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let lines = String::from_utf8(out.stdout).expect("utf-8");
    let lines = lines
        .lines()
        .map(|l| serde_json::from_str(l).expect("JSON"))
        .collect();
    (lines, std::fs::read(&ts).expect("read"))
}

/// AM-ATV when it is asked for: the radio is 1.75 MHz below the carrier.
#[test]
fn receives_am_atv() {
    let signal = TestSignal {
        sound: Some((4.5, 25.0)),
        offset_mhz: 0.01,
        ..TestSignal::new(System::Ntsc)
    };
    let cap = cs8(&at_rate(&signal.am(0.6, false), 20e6, -1.75e6));
    let (lines, ts) = received(&cap, &["--standard", "am", "--freq", "439.25"]);
    let last = lines.last().expect("a status");
    assert_eq!(last["standard"], "AM-ATV", "{last}");
    assert_eq!(last["hardware"]["atv"]["sound_mhz"], 4.5, "{last}");
    assert_eq!(last["hardware"]["atv"]["inverted"], false);
    assert!((last["cfo_hz"].as_f64().expect("cfo") - 10e3).abs() < 200.0);
    assert!(ts.len() > 400_000, "{}", ts.len());
}

/// `--auto` on recordings: AM in one made for an 8 MHz channel, 9.14 Msps, and FM in one made
/// with --standard fm. Nothing is decoded on another frequency.
#[test]
fn finds_analogue_signals() {
    let rate = 64e6 / 7.0;
    let mut rng = Noise::new(4);
    let mut quiet: Vec<(f32, f32)> = (0..(0.6 * rate) as usize)
        .map(|_| (0.02 * rng.gauss() as f32, 0.02 * rng.gauss() as f32))
        .collect();
    let args = ["--auto", "--bw", "8", "--freq", "439.25"];
    let signal = TestSignal {
        sound: Some((4.5, 25.0)),
        deviation_mhz: 3.0,
        ..TestSignal::new(System::Ntsc)
    };
    let am = at_rate(&signal.am(1.2, true), rate, 1.75e6);
    let fm = signal.fm(1.2);
    let fm_args = ["--auto", "--standard", "fm", "--freq", "1255"];
    for (x, name, args) in [(&fm, "FM-ATV", &fm_args[..]), (&am, "AM-ATV", &args[..])] {
        let cap = cs8(&[&quiet[..], x].concat());
        let (lines, ts) = received(&cap, args);
        let last = lines.last().expect("a status");
        assert_eq!(last["standard"], name);
        assert_eq!(last["ts_locked"], true);
        assert_eq!(last["hardware"]["atv"]["colour"], true);
        // from where it was first seen on
        assert!(ts.len() > 700_000, "{name}: {}", ts.len());
    }
    // only the digital ones are asked for
    let (lines, ts) = received(&cs8(&am), &[&args[..], &["--standard", "t2"]].concat());
    assert_eq!(lines.last().expect("a status")["ts_locked"], false);
    assert!(ts.is_empty());
    // the same signal 2 MHz lower is not on the frequency
    let (lines, ts) = received(&cs8(&at_rate(&signal.am(1.0, true), rate, 3.75e6)), &args);
    assert_eq!(lines.last().expect("a status")["ts_locked"], false);
    assert!(ts.is_empty());
    // when the picture ends the search goes on
    quiet.resize((3.5 * rate) as usize, (0.01, 0.0));
    let (lines, _) = received(&cs8(&[&am[..], &quiet].concat()), &args);
    let last = lines.last().expect("a status");
    assert_eq!(last["standard"], "searching");
    assert!(last.get("hardware").is_none());
}
