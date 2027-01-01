// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! The program from the command line, without a radio.

#[path = "../../../crates/datv-hackrf/tests/common/mod.rs"]
mod common;

use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_datv-rtlsdr-rx"))
        .args(args)
        .env_remove("RUST_LOG")
        .output()
        .expect("run datv-rtlsdr-rx")
}

/// Finds a channel in a recording, writes its stream, and prints the status that
/// docs/STATUS.md describes. A recording of the recording decodes to the same stream.
#[test]
fn decodes_a_recording() {
    let dir = tempfile::tempdir().expect("tmp");
    let path = |n: &str| dir.path().join(n).to_str().expect("utf-8").to_owned();
    let (cap, ts, again, ts2) = (path("cap.cu8"), path("a.ts"), path("b.cs8"), path("b.ts"));
    let channel = common::dvbt(1.0, 1.6, "SERVICE");
    let radio = common::Radio {
        rate: 2.4e6,
        ..common::Radio::default()
    };
    let part = common::Part {
        channel: &channel,
        offset_hz: 5e3,
        snr_db: 15.0,
        at: 0.0,
    };
    let iq = common::capture(radio, &[part], 1.6);
    std::fs::write(&cap, iq.iter().map(|&v| v as u8 ^ 0x80).collect::<Vec<_>>()).expect("write");
    let input = ["--iq-file", &cap, "--iq-format", "cu8", "--freq", "435.25"];

    let out = run(&[&input[..], &["--auto", "--json"]].concat());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let text = String::from_utf8_lossy(&out.stdout);
    let last: serde_json::Value =
        serde_json::from_str(text.lines().last().expect("a status line")).expect("JSON");
    assert_eq!(last["status_version"], 1);
    assert_eq!(last["ts_locked"], true, "{err}");
    assert_eq!(last["standard"], "DVB-T");
    assert_eq!(last["bandwidth_mhz"], 1.0);
    assert_eq!(last["hardware"]["radio_rate"], 2.4e6);
    assert!(last["hardware"]["input_dbfs"].as_f64().expect("level") < -3.0);
    assert_eq!(last["spectrum"]["span_mhz"], 2.4);

    let out = run(&[
        &input[..],
        &["--bw", "1", "--ts-out", &ts, "--record", &again],
    ]
    .concat());
    assert!(out.status.success());
    let out = run(&["--iq-file", &again, "--bw", "1", "--ts-out", &ts2]);
    assert!(out.status.success());
    let packets = std::fs::read(&ts).expect("ts");
    assert!(packets.windows(7).any(|w| w == b"SERVICE"));
    assert!(packets == std::fs::read(&ts2).expect("ts"));
}

/// Codec 2 voice stays as it is, and becomes MP2 with `--codec2`.
#[test]
fn voice_as_mp2() {
    let dir = tempfile::tempdir().expect("tmp");
    let path = |n: &str| dir.path().join(n).to_str().expect("utf-8").to_owned();
    let (cap, plain, heard) = (path("cap.cu8"), path("plain.ts"), path("heard.ts"));
    let frames = include_bytes!("../../../crates/datv-codec2/tests/data/3200.bit").repeat(8);
    let voice = datv_codec2::gen::Transmission {
        mode: 0,
        frames: &frames,
        callsign: "N0CALL",
        test_station: true,
        pts: 90_000,
    }
    .stream(1);
    // the first frames go by until the receiver locks
    let mut ts = [[0x47, 0x1F, 0xFF, 0x10].as_slice(), &[0xFF; 184]]
        .concat()
        .repeat(700);
    ts.extend(&voice);
    let channel = common::dvbt2_of(1.0, &ts);
    let seconds = channel.iq.len() as f64 / channel.native;
    let radio = common::Radio {
        rate: 2.4e6,
        ..common::Radio::default()
    };
    let part = common::Part {
        channel: &channel,
        offset_hz: 0.0,
        snr_db: 20.0,
        at: 0.0,
    };
    let iq = common::capture(radio, &[part], seconds);
    std::fs::write(&cap, iq.iter().map(|&v| v as u8 ^ 0x80).collect::<Vec<_>>()).expect("write");
    let input = ["--iq-file", &cap, "--iq-format", "cu8", "--bw", "1"];

    assert!(run(&[&input[..], &["--ts-out", &plain]].concat())
        .status
        .success());
    let out = run(&[&input[..], &["--ts-out", &heard, "--codec2"]].concat());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    assert!(
        err.contains("Codec 2 voice from N0CALL_TEST, 3200 bit/s"),
        "{err}"
    );
    let plain = std::fs::read(&plain).expect("ts");
    assert!(plain.windows(voice.len()).any(|w| w == voice));
    let mut wanted = Vec::new();
    datv_codec2::VoiceToMp2::new().process(&plain, &mut wanted);
    assert!(wanted.len() > plain.len());
    assert!(std::fs::read(&heard).expect("ts") == wanted);
}

/// Without the radio asked for: exit code 3, and the reason.
#[test]
fn no_radio() {
    let out = run(&["--serial", "no-such-serial-number"]);
    let err = String::from_utf8_lossy(&out.stderr);
    // some CI machines have no USB at all, which is another failure
    if err.contains("no RTL-SDR found") {
        assert_eq!(out.status.code(), Some(3), "{err}");
    } else {
        assert_eq!(out.status.code(), Some(1), "{err}");
    }
}

/// Settings that are refused leave an earlier recording alone.
#[test]
fn a_refusal_keeps_the_output() {
    let dir = tempfile::tempdir().expect("tmp");
    let ts = dir.path().join("keep.ts");
    std::fs::write(&ts, "kept").expect("write");
    let out = ["--ts-out", ts.to_str().expect("utf-8")];
    for args in [["--bw", "6"], ["--bw", "0.032"], ["--freq", "2400"]] {
        assert!(!run(&[&args[..], &out].concat()).status.success());
        assert_eq!(std::fs::read(&ts).expect("read"), b"kept", "{args:?}");
    }
}

#[test]
fn refusals() {
    for (args, code, reason) in [
        (&["--bw", "6"][..], 1, "too wide for an RTL-SDR"),
        (&["--freq", "2400"], 1, "range"),
        (&["--offset-khz", "-400"], 1, "tuning offset"),
        (&["--auto", "--record", "x.cs8"], 2, "--record"),
        (&["--iq-file", "missing.cs8"], 1, "cannot read"),
    ] {
        let out = run(args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(code), "{args:?}: {err}");
        assert!(err.contains(reason), "{args:?}: {err}");
    }
}

/// AM-ATV: found with the radio on the carrier, and received when asked for with the radio
/// 0.8 MHz above it. FM-ATV is refused.
#[test]
fn receives_am_atv() {
    use datv_hackrf::atv::gen::{at_rate, cs8, TestSignal};
    let dir = tempfile::tempdir().expect("tmp");
    let path = |n: &str| dir.path().join(n).to_str().expect("utf-8").to_owned();
    let (cap, ts) = (path("cap.cs8"), path("a.ts"));
    let signal = TestSignal::new(datv_hackrf::atv::System::Pal);
    let x = signal.am(1.2, false);
    for (offset, how) in [(0.0, "--auto"), (0.8e6, "--standard=am")] {
        std::fs::write(&cap, cs8(&at_rate(&x, 2.4e6, offset))).expect("write");
        let out = run(&["--iq-file", &cap, "--ts-out", &ts, "--json", how]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{err}");
        let text = String::from_utf8_lossy(&out.stdout);
        let last: serde_json::Value =
            serde_json::from_str(text.lines().last().expect("a status line")).expect("JSON");
        assert_eq!(last["standard"], "AM-ATV", "{err}");
        assert_eq!(last["ts_locked"], true);
        assert!(last["tps"].as_str().expect("tps").starts_with("PAL"));
        assert_eq!(last["hardware"]["atv"]["colour"], false);
        assert!(std::fs::read(&ts).expect("read").len() > 700_000);
    }
    let before = std::fs::read(&ts).expect("read");
    let out = run(&["--standard", "fm", "--ts-out", &ts]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("HackRF"));
    // and the file is as it was
    assert!(std::fs::read(&ts).expect("read") == before);
}
