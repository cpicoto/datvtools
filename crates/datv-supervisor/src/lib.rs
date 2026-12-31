// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! Finds the receivers, asks them to describe themselves, and runs them as child processes.
//!
//! Nothing here knows a particular receiver: what it needs is in the contract they share
//! (docs/CLI.md, docs/STATUS.md).

use std::path::Path;
use std::process::{Command, Stdio};

pub mod args;
pub mod supervisor;
pub mod tools;

pub use supervisor::{Event, LogLine, Outcome, Receiver, Source, State, Supervisor};
pub use tools::{Radio, Tool};

/// A command for a receiver, with all three standard streams piped.
fn command(program: &Path) -> Command {
    let mut c = Command::new(program);
    c.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // the messages are shown as plain text
        .env("NO_COLOR", "1");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        /// No console window for a console program started by a windowed one.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}
