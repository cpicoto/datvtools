// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! OnAir's section 7(b) terms require both attribution lines, unchanged, in `--version` and
//! `--help`: each is a line of its own there.

use std::process::Command;

#[test]
fn version_and_help_show_both_onair_lines() {
    for flag in ["--version", "--help"] {
        let out = Command::new(env!("CARGO_BIN_EXE_datv-rtlsdr-rx"))
            .arg(flag)
            .output()
            .expect("run datv-rtlsdr-rx");
        assert!(out.status.success(), "{flag}: {}", out.status);
        let text = String::from_utf8_lossy(&out.stdout);
        for line in [
            "Based on OnAir by Kristijonas Adomaitis - https://on-air.dev",
            "OnAir contributors: https://github.com/adswill/OnAir-SDR/blob/main/CONTRIBUTORS.md",
        ] {
            assert!(
                text.lines().any(|l| l == line),
                "{flag} lacks {line:?}:\n{text}"
            );
        }
    }
}
