// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! The supervisor (`crates/datv-supervisor`) with the fake receiver as the program it drives.
//! The tests are here because only this package's tests are told where the program is.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver as Events};
use std::time::{Duration, Instant};

use datv_supervisor::{tools, Event, Outcome, Source, State, Supervisor};

fn program() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_datv-fake-rx"))
}

fn args(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| (*s).to_owned()).collect()
}

fn supervisor(limit: Duration) -> (Supervisor, Events<Event>) {
    let (tx, rx) = channel();
    let s = Supervisor::with_stop_limit(limit, move |e| {
        let _ = tx.send(e);
    });
    (s, rx)
}

/// Waits for an event that `f` accepts and gives what it made of it.
fn wait<T>(events: &Events<Event>, mut f: impl FnMut(Event) -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let left = end.saturating_duration_since(Instant::now());
        let e = events.recv_timeout(left).expect("the event in time");
        if let Some(t) = f(e) {
            return t;
        }
    }
}

fn wait_status(events: &Events<Event>, id: u32, locked: bool) {
    wait(events, |e| match e {
        Event::Status { id: i, status } if i == id && status["ts_locked"] == locked => {
            assert!(status.get("spectrum").is_none());
            Some(())
        }
        _ => None,
    });
}

fn wait_end(events: &Events<Event>, id: u32) -> (Outcome, Option<i32>, Option<String>) {
    wait(events, |e| match e {
        Event::Changed { receiver } if receiver.id == id => match receiver.state {
            State::Ended {
                outcome,
                code,
                reason,
            } => Some((outcome, code, reason)),
            _ => None,
        },
        _ => None,
    })
}

const FAST: [&str; 4] = ["--status-ms", "100", "--lock-after", "0.2"];

#[test]
fn finds_the_program_and_its_radios() {
    let folder: PathBuf = program().parent().expect("a folder").into();
    let found = tools::find(&[folder]);
    let fake = found
        .iter()
        .find(|t| t.name == "datv-fake-rx")
        .expect("found");
    assert_eq!(fake.error, None);
    assert!(fake.takes("--serial"));
    assert!(!fake.takes("--nope"));
    let radios = tools::radios(&fake.path, &[]).expect("list");
    let serials: Vec<&str> = radios.iter().map(|r| r.serial.as_str()).collect();
    assert_eq!(serials, ["fake0001", "fake0002"]);
    let bad = tools::radios(&fake.path, &args(&["--nope"])).expect_err("a bad flag");
    assert!(bad.contains("--nope"), "{bad}");
}

#[test]
fn a_program_that_is_no_receiver_is_reported() {
    let dir = tempfile::tempdir().expect("tmp");
    let name = format!("datv-broken-rx{}", std::env::consts::EXE_SUFFIX);
    std::fs::write(dir.path().join(name), "not a program").expect("write");
    let found = tools::find(&[dir.path().into()]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].description, None);
    assert!(found[0].error.is_some());
}

#[test]
fn starts_locks_stops_and_starts_again() {
    let (s, events) = supervisor(Duration::from_secs(8));
    let id = s.start(program(), &args(&FAST)).expect("start");
    wait_status(&events, id, true);
    assert!(s.any_running());
    assert!(s.restart(id).is_err(), "it is running");
    assert!(s.remove(id).is_err(), "it is running");
    s.stop(id);
    assert_eq!(wait_end(&events, id), (Outcome::Stopped, Some(0), None));
    assert!(!s.any_running());

    s.restart(id).expect("restart");
    assert_eq!(s.receivers()[0].status, None, "the last run's is gone");
    wait_status(&events, id, true);
    s.shutdown();
    assert!(!s.any_running());

    let log = s.log(id);
    assert!(log.iter().map(|l| l.seq).eq(0..log.len() as u64));
    let started = |l: &&datv_supervisor::LogLine| {
        l.source == Source::Supervisor && l.text.contains("--json --stdin-watch")
    };
    assert_eq!(log.iter().filter(started).count(), 2);

    s.remove(id).expect("remove");
    assert_eq!(s.receivers(), []);
    let next = s.start(program(), &args(&FAST)).expect("start");
    assert_ne!(next, id, "ids are not used twice");
    s.shutdown();
}

#[test]
fn runs_several_and_one_failing_leaves_the_other() {
    let (s, events) = supervisor(Duration::from_secs(8));
    let good = s.start(program(), &args(&FAST)).expect("start");
    let mut a = args(&FAST);
    a.extend(args(&["--fail-after", "0.5"]));
    let bad = s.start(program(), &a).expect("start");
    let (outcome, code, reason) = wait_end(&events, bad);
    assert_eq!((outcome, code), (Outcome::Failed, Some(1)));
    assert_eq!(reason.as_deref(), Some("the fake radio was lost"));
    let messages = s.log(bad);
    assert!(messages
        .iter()
        .any(|l| l.source == Source::Message && l.text.contains("was lost")));
    wait_status(&events, good, true);
    s.shutdown();
}

#[test]
fn a_bad_flag_is_the_reason() {
    let (s, events) = supervisor(Duration::from_secs(8));
    let id = s.start(program(), &args(&["--nope"])).expect("start");
    let (outcome, code, reason) = wait_end(&events, id);
    assert_eq!((outcome, code), (Outcome::Failed, Some(2)));
    let reason = reason.expect("a reason");
    assert!(reason.contains("--nope"), "{reason}");
}

#[test]
fn a_receiver_that_does_not_stop_is_killed() {
    let (s, events) = supervisor(Duration::from_millis(500));
    let mut a = args(&FAST);
    a.push("--ignore-stop".into());
    let id = s.start(program(), &a).expect("start");
    wait_status(&events, id, true);
    s.stop(id);
    assert_eq!(wait_end(&events, id).0, Outcome::Killed);
    assert!(s
        .log(id)
        .iter()
        .any(|l| l.text.contains("antenna power may still be on")));
}

#[test]
fn a_missing_program_is_an_error() {
    let (s, _events) = supervisor(Duration::from_secs(8));
    assert!(s.start(Path::new("/nope/datv-no-rx"), &[]).is_err());
    assert_eq!(s.receivers(), []);
}
