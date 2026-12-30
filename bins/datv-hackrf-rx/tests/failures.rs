// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! How the program ends when something goes wrong, or on Ctrl+C. No radio needed.

use std::path::Path;
use std::process::{Command, Output};

fn program() -> Command {
    Command::new(env!("CARGO_BIN_EXE_datv-hackrf-rx"))
}

/// Decodes `input` with `extra` arguments.
fn decode(input: &Path, extra: &[&str]) -> Output {
    program()
        .arg("--iq-file")
        .arg(input)
        .args(["--status-ms", "100"])
        .args(extra)
        .output()
        .expect("run datv-hackrf-rx")
}

fn assert_fails(out: &Output, text: &str) {
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains(text), "{err}");
}

#[test]
fn refuses_to_overwrite_the_input() {
    let dir = tempfile::tempdir().expect("tmp");
    let cap = dir.path().join("cap.cs8");
    let samples: Vec<u8> = (0..=255).cycle().take(100_000).collect();
    std::fs::write(&cap, &samples).expect("write");
    std::fs::create_dir(dir.path().join("sub")).expect("mkdir");
    let names = vec![cap.clone(), dir.path().join("sub/../cap.cs8")];
    #[cfg(unix)]
    let names = {
        let (sym, hard) = (dir.path().join("sym"), dir.path().join("hard"));
        std::os::unix::fs::symlink(&cap, &sym).expect("symlink");
        std::fs::hard_link(&cap, &hard).expect("hard link");
        [names, vec![sym, hard]].concat()
    };
    for flag in ["--ts-out", "--record"] {
        for name in &names {
            let out = decode(&cap, &[flag, name.to_str().expect("utf-8")]);
            assert_fails(&out, flag);
            assert!(
                std::fs::read(&cap).expect("read") == samples,
                "{flag} {} changed the input",
                name.display()
            );
        }
        // another file, existing or not, is fine
        let other = dir.path().join("other");
        for _ in 0..2 {
            let out = decode(&cap, &[flag, other.to_str().expect("utf-8")]);
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}

/// The TS and the recording in one file would overwrite each other, new file or not.
#[test]
fn refuses_one_file_for_both_outputs() {
    let dir = tempfile::tempdir().expect("tmp");
    let cap = dir.path().join("cap.cs8");
    std::fs::write(&cap, [0u8; 4096]).expect("write");
    std::fs::create_dir(dir.path().join("sub")).expect("mkdir");
    let outputs = |ts: &Path, rec: &Path| {
        let (ts, rec) = (ts.to_str().expect("utf-8"), rec.to_str().expect("utf-8"));
        decode(&cap, &["--ts-out", ts, "--record", rec])
    };
    let new = dir.path().join("new");
    let same = "--ts-out and --record are the same file";
    assert_fails(&outputs(&new, &dir.path().join("sub/../new")), same);
    // an existing file is refused before it is truncated
    let old = dir.path().join("old");
    std::fs::write(&old, b"keep").expect("write");
    assert_fails(&outputs(&old, &old), same);
    assert_eq!(std::fs::read(&old).expect("read"), b"keep");
    assert!(outputs(&dir.path().join("a"), &dir.path().join("b"))
        .status
        .success());
}

/// A missing input must not be created by an output of the same name and then "decoded".
#[test]
fn a_missing_input_is_an_error_and_stays_missing() {
    let dir = tempfile::tempdir().expect("tmp");
    let cap = dir.path().join("missing.cs8");
    for flag in ["--ts-out", "--record"] {
        let out = decode(&cap, &[flag, cap.to_str().expect("utf-8")]);
        assert_fails(&out, "cannot read");
        assert!(!cap.exists(), "{flag} created the input");
    }
}

/// The end of the input is noticed at once, not at the next status line.
#[test]
fn ends_without_waiting_for_the_next_status() {
    let dir = tempfile::tempdir().expect("tmp");
    let cap = dir.path().join("cap.cs8");
    std::fs::write(&cap, [0u8; 4096]).expect("write");
    let t0 = std::time::Instant::now();
    let out = program()
        .arg("--iq-file")
        .arg(&cap)
        .args(["--json", "--status-ms", "60000"])
        .output()
        .expect("run datv-hackrf-rx");
    assert!(out.status.success());
    assert!(t0.elapsed().as_secs() < 30, "{:?}", t0.elapsed());
    assert_eq!(String::from_utf8_lossy(&out.stdout).lines().count(), 1);
}

/// A directory opens on Unix and fails at the first read; Windows refuses to open it.
#[test]
fn an_input_that_cannot_be_read_is_an_error() {
    let dir = tempfile::tempdir().expect("tmp");
    assert_fails(&decode(dir.path(), &[]), &dir.path().display().to_string());
}

#[test]
fn a_recording_that_cannot_be_written_is_an_error() {
    let dir = tempfile::tempdir().expect("tmp");
    let cap = dir.path().join("cap.cs8");
    std::fs::write(&cap, [0u8; 4096]).expect("write");
    let rec = dir.path().join("missing").join("rec.cs8");
    assert_fails(
        &decode(&cap, &["--record", rec.to_str().expect("utf-8")]),
        "cannot record",
    );
}

/// Ctrl+C, `kill` and a closed terminal take the clean way out, as `--seconds` does: a normal
/// exit, not death by signal, so the radio stops and the antenna power goes off.
/// (Sending a Ctrl+C on Windows needs unsafe code, so this runs on Linux and macOS only.)
#[cfg(unix)]
#[test]
fn ctrl_c_stops_cleanly() {
    stops_cleanly_on("INT");
}

#[cfg(unix)]
#[test]
fn kill_stops_cleanly() {
    stops_cleanly_on("TERM");
}

#[cfg(unix)]
#[test]
fn a_closed_terminal_stops_cleanly() {
    stops_cleanly_on("HUP");
}

#[cfg(unix)]
fn stops_cleanly_on(signal: &str) {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().expect("tmp");
    let cap = dir.path().join("cap.cs8");
    // two minutes of silence at the radio's pace (a sparse file)
    std::fs::File::create(&cap)
        .and_then(|f| f.set_len(2 * 9_142_857 * 120))
        .expect("capture");
    let mut child = program()
        .arg("--iq-file")
        .arg(&cap)
        .args(["--realtime", "--json", "--status-ms", "100"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("run datv-hackrf-rx");
    let mut lines = BufReader::new(child.stdout.take().expect("stdout")).lines();
    let first = lines.next().expect("a status line").expect("read");
    assert!(first.contains("\"running\":true"), "{first}");
    let sent = Command::new("kill")
        .args([&format!("-{signal}"), &child.id().to_string()])
        .status()
        .expect("kill");
    assert!(sent.success());
    let t0 = Instant::now();
    let reader = std::thread::spawn(move || lines.for_each(drop));
    let status = loop {
        if let Some(s) = child.try_wait().expect("wait") {
            break s;
        }
        if t0.elapsed() > Duration::from_secs(30) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("still running 30 s after SIG{signal}");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    reader.join().expect("reader");
    assert_eq!(status.code(), Some(0), "SIG{signal}: {status}");
}
