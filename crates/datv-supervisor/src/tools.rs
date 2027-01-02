// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! Which receivers there are, what they say about themselves, and which radios they see.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

/// How long a program may take to describe itself.
const DESCRIBE_LIMIT: Duration = Duration::from_secs(10);
/// How long it may take to list its radios: some are looked for on the network.
const LIST_LIMIT: Duration = Duration::from_secs(20);

/// A receiver program found in a folder.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Tool {
    /// The file name without its extension, for example `datv-hackrf-rx`.
    pub name: String,
    pub path: PathBuf,
    /// What `--describe` printed; `None` if the program did not describe itself.
    pub description: Option<Value>,
    /// Why there is no description.
    pub error: Option<String>,
}

impl Tool {
    /// Whether the program has this flag (`--serial`), by its own description.
    pub fn takes(&self, flag: &str) -> bool {
        self.description
            .as_ref()
            .and_then(|d| d["parameters"].as_array())
            .is_some_and(|ps| ps.iter().any(|p| p["flag"] == flag))
    }
}

/// One radio a receiver can open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Radio {
    /// For `--serial`; empty if the program did not give one.
    pub serial: String,
    /// For people.
    pub label: String,
}

/// The receiver programs in `folders`, each asked to describe itself. The first folder that
/// has a program of some name wins.
pub fn find(folders: &[PathBuf]) -> Vec<Tool> {
    let mut found: Vec<(String, PathBuf)> = Vec::new();
    for folder in folders {
        let Ok(entries) = std::fs::read_dir(folder) else {
            continue;
        };
        for path in entries.filter_map(|e| Some(e.ok()?.path())) {
            if let Some(name) = receiver_name(&path) {
                if path.is_file() && !found.iter().any(|(n, _)| *n == name) {
                    found.push((name, path));
                }
            }
        }
    }
    found.sort();
    std::thread::scope(|s| {
        let asked: Vec<_> = found
            .iter()
            .map(|(name, path)| (name, path, s.spawn(|| describe(path))))
            .collect();
        asked
            .into_iter()
            .map(|(name, path, answer)| {
                let answer = answer
                    .join()
                    .unwrap_or_else(|_| Err("asking it failed".into()));
                let (description, error) = match answer {
                    Ok(d) => (Some(d), None),
                    Err(e) => (None, Some(e)),
                };
                Tool {
                    name: name.clone(),
                    path: path.clone(),
                    description,
                    error,
                }
            })
            .collect()
    })
}

/// `datv-<hardware>-rx`, with the extension programs have on this system.
fn receiver_name(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let name = name.strip_suffix(std::env::consts::EXE_SUFFIX)?;
    let hardware = name.strip_prefix("datv-")?.strip_suffix("-rx")?;
    (!hardware.is_empty()).then(|| name.to_owned())
}

fn describe(program: &Path) -> Result<Value, String> {
    let out = run(program, &["--describe".into()], DESCRIBE_LIMIT)?;
    match serde_json::from_str::<Value>(&out) {
        Ok(d) if d["parameters"].is_array() => Ok(d),
        _ => Err("--describe did not print a description".into()),
    }
}

/// The radios `program` sees. `args` are those it would be started with: a receiver may need
/// them to know where to look.
pub fn radios(program: &Path, args: &[String]) -> Result<Vec<Radio>, String> {
    let mut all = args.to_vec();
    for flag in ["--list", "--json"] {
        if !crate::args::has(&all, flag) {
            all.push(flag.into());
        }
    }
    let out = run(program, &all, LIST_LIMIT)?;
    Ok(out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(radio)
        .collect())
}

/// A line of `--list`: a JSON object, or text from a program without the JSON form.
fn radio(line: &str) -> Radio {
    match serde_json::from_str::<Value>(line) {
        Ok(d) if d.is_object() => {
            let text = |k: &str| d[k].as_str().unwrap_or_default().to_owned();
            let parts = [text("name"), text("serial"), text("bus").replace('"', "")];
            Radio {
                serial: text("serial"),
                label: parts
                    .into_iter()
                    .filter(|p| !p.is_empty())
                    .collect::<Vec<_>>()
                    .join(", "),
            }
        }
        _ => Radio {
            serial: String::new(),
            label: line.to_owned(),
        },
    }
}

/// Runs a program that ends by itself and gives its standard output; on a failure, the reason
/// it gave.
fn run(program: &Path, args: &[String], limit: Duration) -> Result<String, String> {
    let mut child = crate::command(program)
        .args(args)
        .spawn()
        .map_err(|e| format!("cannot start it: {e}"))?;
    drop(child.stdin.take());
    let reader = |stream: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut s) = stream {
                // what was read before an error is still worth having
                let _ = s.read_to_end(&mut bytes);
            }
            String::from_utf8_lossy(&bytes).into_owned()
        })
    };
    let out = reader(child.stdout.take().map(|s| Box::new(s) as _));
    let err = reader(child.stderr.take().map(|s| Box::new(s) as _));
    let end = Instant::now() + limit;
    let status = loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(s) => break s,
            None if Instant::now() >= end => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("no answer within {} s", limit.as_secs()));
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    };
    let out = out.join().unwrap_or_default();
    let err = err.join().unwrap_or_default();
    if status.success() {
        return Ok(out);
    }
    Err(reason(err.lines(), status.code()).unwrap_or_else(|| status.to_string()))
}

/// Whether a message is the heading of a backtrace, as `RUST_BACKTRACE` asks for.
pub(crate) fn starts_backtrace(line: &str) -> bool {
    line.trim().eq_ignore_ascii_case("stack backtrace:")
}

/// Why a receiver failed, from its messages: the last one, or for a bad command line (exit code
/// 2), where advice follows it, the one that says what is wrong.
pub(crate) fn reason<'a>(
    messages: impl Iterator<Item = &'a str> + Clone,
    code: Option<i32>,
) -> Option<String> {
    // the backtrace of a failure is advice too, as is how to get one
    let end = messages.clone().position(starts_backtrace);
    let lines = messages
        .take(end.unwrap_or(usize::MAX))
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("note: "));
    let usage = (code == Some(2))
        .then(|| lines.clone().filter(|l| l.starts_with("error:")).last())
        .flatten();
    let line = usage.or_else(|| lines.last())?;
    let line = ["error: ", "Error: "]
        .iter()
        .find_map(|p| line.strip_prefix(p))
        .unwrap_or(line);
    Some(line.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let exe = |n: &str| PathBuf::from(format!("{n}{}", std::env::consts::EXE_SUFFIX));
        assert_eq!(
            receiver_name(&exe("datv-hackrf-rx")).as_deref(),
            Some("datv-hackrf-rx")
        );
        for other in ["datv-rx", "datv--rx", "datv-gui", "x-datv-hackrf-rx"] {
            assert_eq!(receiver_name(&exe(other)), None, "{other}");
        }
        assert_eq!(receiver_name(Path::new("datv-hackrf-rx.d")), None);
    }

    #[test]
    fn radio_lines() {
        let r = radio(r#"{"serial":"01","name":"NESDR","bus":"1","vendor_id":3034}"#);
        assert_eq!(
            (r.serial.as_str(), r.label.as_str()),
            ("01", "NESDR, 01, 1")
        );
        let r = radio("a1b2 (pid 6089, 1)");
        assert_eq!(
            (r.serial.as_str(), r.label.as_str()),
            ("", "a1b2 (pid 6089, 1)")
        );
    }

    #[test]
    fn reasons() {
        let usage =
            "error: unexpected argument '--x' found\n\nUsage: y\n\nFor more, try '--help'.\n";
        assert_eq!(
            reason(usage.lines(), Some(2)).as_deref(),
            Some("unexpected argument '--x' found")
        );
        let failed = "INFO tuned\nError: the radio was lost\n";
        assert_eq!(
            reason(failed.lines(), Some(1)).as_deref(),
            Some("the radio was lost")
        );
        let traced = "Error: the radio was lost\n\nStack backtrace:\n   0: main\n   1: _start\n";
        assert_eq!(
            reason(traced.lines(), Some(1)).as_deref(),
            Some("the radio was lost")
        );
        let panicked =
            "thread 'main' panicked at a.rs:1:2:\nbroken\nnote: run with `RUST_BACKTRACE=1`\n";
        assert_eq!(
            reason(panicked.lines(), Some(101)).as_deref(),
            Some("broken")
        );
        assert_eq!(reason("\n".lines(), Some(1)), None);
    }

    #[test]
    fn a_folder_without_receivers_or_no_folder() {
        let dir = tempfile::tempdir().expect("tmp");
        std::fs::write(dir.path().join("readme.txt"), "x").expect("write");
        assert_eq!(find(&[dir.path().into(), dir.path().join("no")]), []);
    }
}
