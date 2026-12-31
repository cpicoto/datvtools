// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! Runs receivers as child processes, any number at once.
//!
//! Three threads per running receiver: one reads its status lines, one its messages, and one
//! owns the process, stops it on request and reports how it ended.

use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::mpsc::{Receiver as Requests, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;

use crate::args;

/// How long a receiver may take to stop the radio and end, before its process is ended for it.
const STOP_LIMIT: Duration = Duration::from_secs(8);
/// How many messages of each receiver are kept.
const LOG_LINES: usize = 2000;
/// How often the process is looked at.
const POLL: Duration = Duration::from_millis(30);

/// What a receiver is doing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum State {
    Running,
    /// Asked to stop, still running.
    Stopping,
    Ended {
        outcome: Outcome,
        /// The exit code; `None` if a signal ended the process.
        code: Option<i32>,
        /// What went wrong, for people. Only with [`Outcome::Failed`].
        reason: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// It stopped cleanly: asked to, or because it was done.
    Stopped,
    /// It ended with an error or crashed.
    Failed,
    /// It did not stop when asked and the process was ended, so the radio was not stopped.
    Killed,
}

/// One receiver, running or ended.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Receiver {
    pub id: u32,
    pub name: String,
    pub command_line: String,
    #[serde(flatten)]
    pub state: State,
    /// The last status line of this run, without its `spectrum`.
    pub status: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// Written by the supervisor.
    Supervisor,
    /// The receiver's standard error.
    Message,
    /// Something on the receiver's standard output that is no status line.
    Output,
}

/// One line of a receiver's log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogLine {
    /// Counts up from 0 for each receiver, without gaps.
    pub seq: u64,
    /// Milliseconds since 1970.
    pub at_ms: u64,
    pub source: Source,
    pub text: String,
}

/// Something happened to a receiver.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// It was started, is stopping, or has ended.
    Changed {
        receiver: Receiver,
    },
    /// A status line, without its `spectrum`.
    Status {
        id: u32,
        status: Value,
    },
    Log {
        id: u32,
        line: LogLine,
    },
}

struct Entry {
    receiver: Receiver,
    program: PathBuf,
    args: Vec<String>,
    /// To the thread that owns the process.
    stop: Sender<()>,
    log: VecDeque<LogLine>,
    next_seq: u64,
}

#[derive(Default)]
struct Entries {
    by_id: BTreeMap<u32, Entry>,
    /// Ids are not used twice, so a window of a removed receiver never shows another one.
    last_id: u32,
}

struct Shared {
    entries: Mutex<Entries>,
    emit: Box<dyn Fn(Event) + Send + Sync>,
    stop_limit: Duration,
}

/// Starts, watches and stops receivers.
///
/// Dropping it does not stop them; call [`Supervisor::shutdown`]. If the whole program ends,
/// their standard input closes and they stop by themselves.
#[derive(Clone)]
pub struct Supervisor(Arc<Shared>);

impl Supervisor {
    /// `emit` is called from the supervisor's threads and must not wait for the supervisor.
    pub fn new(emit: impl Fn(Event) + Send + Sync + 'static) -> Self {
        Self::with_stop_limit(STOP_LIMIT, emit)
    }

    /// As [`Supervisor::new`], with another time for a receiver to stop in.
    pub fn with_stop_limit(limit: Duration, emit: impl Fn(Event) + Send + Sync + 'static) -> Self {
        Self(Arc::new(Shared {
            entries: Mutex::default(),
            emit: Box::new(emit),
            stop_limit: limit,
        }))
    }

    /// Starts `program` with `args` and `--json --stdin-watch`, and gives the receiver's id.
    pub fn start(&self, program: &Path, args: &[String]) -> Result<u32, String> {
        let mut all = args.to_vec();
        for flag in ["--json", "--stdin-watch"] {
            if !args::has(&all, flag) {
                all.push(flag.into());
            }
        }
        let name = program
            .file_stem()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let shown = program.to_string_lossy();
        let command_line =
            args::join(std::iter::once(shown.as_ref()).chain(all.iter().map(String::as_str)));
        let child = spawn(program, &all)?;
        let (stop, requests) = std::sync::mpsc::channel();
        let mut entries = self.0.lock();
        entries.last_id += 1;
        let id = entries.last_id;
        entries.by_id.insert(
            id,
            Entry {
                receiver: Receiver {
                    id,
                    name,
                    command_line,
                    state: State::Running,
                    status: None,
                },
                program: program.to_owned(),
                args: all,
                stop,
                log: VecDeque::new(),
                next_seq: 0,
            },
        );
        drop(entries);
        self.0.watch(id, child, requests);
        Ok(id)
    }

    /// Starts an ended receiver again with the same arguments. It keeps its id and its log.
    pub fn restart(&self, id: u32) -> Result<(), String> {
        let (child, requests) = {
            let mut entries = self.0.lock();
            let e = entries.by_id.get_mut(&id).ok_or("no such receiver")?;
            if !matches!(e.receiver.state, State::Ended { .. }) {
                return Err("it is still running".into());
            }
            let child = spawn(&e.program, &e.args)?;
            let (stop, requests) = std::sync::mpsc::channel();
            e.stop = stop;
            e.receiver.state = State::Running;
            e.receiver.status = None;
            (child, requests)
        };
        self.0.watch(id, child, requests);
        Ok(())
    }

    /// Asks a receiver to stop. An [`Event::Changed`] says when it has. Nothing happens if it is
    /// not running.
    pub fn stop(&self, id: u32) {
        if let Some(e) = self.0.lock().by_id.get(&id) {
            // fails once the receiver has ended
            let _ = e.stop.send(());
        }
    }

    /// Forgets an ended receiver and its log.
    pub fn remove(&self, id: u32) -> Result<(), String> {
        let mut entries = self.0.lock();
        match entries.by_id.get(&id) {
            Some(e) if !matches!(e.receiver.state, State::Ended { .. }) => {
                Err("it is still running".into())
            }
            _ => {
                entries.by_id.remove(&id);
                Ok(())
            }
        }
    }

    /// All receivers that were started and not removed, in that order.
    pub fn receivers(&self) -> Vec<Receiver> {
        let entries = self.0.lock();
        entries.by_id.values().map(|e| e.receiver.clone()).collect()
    }

    /// The messages kept of a receiver, oldest first.
    pub fn log(&self, id: u32) -> Vec<LogLine> {
        let entries = self.0.lock();
        entries
            .by_id
            .get(&id)
            .map(|e| e.log.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Whether any receiver has not ended yet.
    pub fn any_running(&self) -> bool {
        let entries = self.0.lock();
        entries
            .by_id
            .values()
            .any(|e| !matches!(e.receiver.state, State::Ended { .. }))
    }

    /// Stops all receivers and waits until they have ended.
    pub fn shutdown(&self) {
        for r in self.receivers() {
            self.stop(r.id);
        }
        let end = Instant::now() + self.0.stop_limit + Duration::from_secs(2);
        while self.any_running() && Instant::now() < end {
            std::thread::sleep(POLL);
        }
    }
}

fn spawn(program: &Path, args: &[String]) -> Result<Child, String> {
    crate::command(program)
        .args(args)
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", program.display()))
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Entries> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes a receiver's state and tells about it.
    fn set_state(&self, id: u32, state: State) {
        let receiver = {
            let mut entries = self.lock();
            let Some(e) = entries.by_id.get_mut(&id) else {
                return;
            };
            e.receiver.state = state;
            e.receiver.clone()
        };
        (self.emit)(Event::Changed { receiver });
    }

    fn log(&self, id: u32, source: Source, text: String) {
        let at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        let line = {
            let mut entries = self.lock();
            let Some(e) = entries.by_id.get_mut(&id) else {
                return;
            };
            let line = LogLine {
                seq: e.next_seq,
                at_ms,
                source,
                text,
            };
            e.next_seq += 1;
            if e.log.len() == LOG_LINES {
                e.log.pop_front();
            }
            e.log.push_back(line.clone());
            line
        };
        (self.emit)(Event::Log { id, line });
    }

    /// Starts the threads that follow a process.
    fn watch(self: &Arc<Self>, id: u32, mut child: Child, requests: Requests<()>) {
        let command_line = {
            let entries = self.lock();
            let e = entries.by_id.get(&id);
            e.map(|e| e.receiver.command_line.clone())
        };
        self.log(
            id,
            Source::Supervisor,
            format!("Started: {}", command_line.unwrap_or_default()),
        );
        self.set_state(id, State::Running);
        let (me, stdout) = (self.clone(), child.stdout.take());
        let out = std::thread::spawn(move || {
            each_line(stdout, |line| me.output_line(id, line));
        });
        let (me, stderr) = (self.clone(), child.stderr.take());
        let err = std::thread::spawn(move || {
            // the last messages say why it failed, except for a backtrace, which can be long
            let mut last: VecDeque<String> = VecDeque::new();
            let mut backtrace = false;
            each_line(stderr, |line| {
                backtrace |= crate::tools::starts_backtrace(&line);
                if !backtrace {
                    if last.len() == 20 {
                        last.pop_front();
                    }
                    last.push_back(line.clone());
                }
                me.log(id, Source::Message, line);
            });
            last
        });
        let me = self.clone();
        std::thread::spawn(move || me.own(id, child, &requests, out, err));
    }

    /// A line on standard output: the status, or anything else.
    fn output_line(&self, id: u32, line: String) {
        let status = match serde_json::from_str::<Value>(&line) {
            Ok(Value::Object(mut o)) if !o.contains_key("event") => {
                // large, and nothing here shows it yet
                o.remove("spectrum");
                Value::Object(o)
            }
            _ => {
                if !line.trim().is_empty() {
                    self.log(id, Source::Output, line);
                }
                return;
            }
        };
        if let Some(e) = self.lock().by_id.get_mut(&id) {
            e.receiver.status = Some(status.clone());
        }
        (self.emit)(Event::Status { id, status });
    }

    /// Waits for the process to end, or stops it when asked.
    fn own(
        &self,
        id: u32,
        mut child: Child,
        requests: &Requests<()>,
        out: JoinHandle<()>,
        err: JoinHandle<VecDeque<String>>,
    ) {
        let mut stdin = child.stdin.take();
        let mut kill_at: Option<Instant> = None;
        let mut killed = false;
        let exit = loop {
            match child.try_wait() {
                Ok(None) => {}
                Ok(Some(status)) => break Ok(status),
                Err(e) => break Err(e.to_string()),
            }
            match requests.recv_timeout(POLL) {
                Ok(()) if kill_at.is_none() => {
                    // the receiver sees its standard input end, and stops
                    drop(stdin.take());
                    kill_at = Some(Instant::now() + self.stop_limit);
                    self.set_state(id, State::Stopping);
                }
                Ok(()) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => std::thread::sleep(POLL),
            }
            if !killed && kill_at.is_some_and(|t| Instant::now() >= t) {
                killed = true;
                let limit = self.stop_limit.as_secs_f64();
                self.log(
                    id,
                    Source::Supervisor,
                    format!("It did not stop within {limit} s, so its process was ended. The radio was not stopped: antenna power may still be on."),
                );
                // fails only if it has just ended
                let _ = child.kill();
            }
        };
        // everything it wrote comes before the news that it ended
        let _ = out.join();
        let last = err.join().unwrap_or_default();
        let (outcome, code, reason) = match exit {
            Ok(s) if s.success() => (Outcome::Stopped, s.code(), None),
            Ok(s) if killed => (Outcome::Killed, s.code(), None),
            Ok(s) => {
                let why = crate::tools::reason(last.iter().map(String::as_str), s.code());
                (
                    Outcome::Failed,
                    s.code(),
                    Some(why.unwrap_or_else(|| s.to_string())),
                )
            }
            Err(e) => (Outcome::Failed, None, Some(e)),
        };
        let text = match (outcome, code) {
            (Outcome::Stopped, _) => "Stopped.".to_owned(),
            (_, Some(c)) => format!("Ended with exit code {c}."),
            (_, None) => "Ended by a signal.".to_owned(),
        };
        self.log(id, Source::Supervisor, text);
        self.set_state(
            id,
            State::Ended {
                outcome,
                code,
                reason,
            },
        );
    }
}

/// Calls `f` for each line of `stream` until it ends.
fn each_line(stream: Option<impl Read>, mut f: impl FnMut(String)) {
    let Some(stream) = stream else { return };
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    // an error means that the process is gone, as the end does
    while matches!(reader.read_until(b'\n', &mut line), Ok(n) if n > 0) {
        let text = String::from_utf8_lossy(&line);
        f(text.trim_end_matches(['\r', '\n']).to_owned());
        line.clear();
    }
}
