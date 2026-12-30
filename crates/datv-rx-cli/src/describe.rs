// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! The `--describe` document (docs/CLI.md): a receiver describes its own flags so that a GUI
//! or a script can build its controls from it.
//!
//! The flag names, types, choices, defaults and help come from the receiver's clap
//! definitions, so the description cannot drift from the real command line. What clap does
//! not know (unit, range, step, whether a value can change while running) comes from a short
//! table of [`Extra`] entries, which [`describe`] checks against the real flags.

use std::any::TypeId;
use std::net::SocketAddr;
use std::path::PathBuf;

use clap::ArgAction;
use serde_json::{json, Map, Value};

/// Version of the description format. Fields are only ever added.
pub const DESCRIBE_VERSION: u32 = 1;

/// Flags that are not parameters a user sets, left out of the description.
const NOT_PARAMETERS: [&str; 6] = ["describe", "list", "help", "version", "json", "stdin-watch"];

/// What clap does not know about one flag.
#[derive(Debug, Clone, Copy, Default)]
pub struct Extra {
    /// The long flag without dashes, as in `--freq` -> `"freq"`.
    pub flag: &'static str,
    pub unit: Option<&'static str>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub step: Option<f64>,
    /// Can be changed while the receiver runs.
    pub live: bool,
}

/// What the receiver is and can do, besides its flags.
#[derive(Debug, Clone, Copy)]
pub struct About<'a> {
    pub hardware: &'a str,
    pub status_version: u32,
    /// Outputs: any of `"udp"`, `"ts-out"`, `"stdout"`.
    pub outputs: &'a [&'a str],
    pub spectrum: bool,
    pub constellation: bool,
}

/// An [`Extra`] names a flag the command does not have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownFlag(pub String);

impl std::fmt::Display for UnknownFlag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "--describe: no flag --{}", self.0)
    }
}

impl std::error::Error for UnknownFlag {}

/// Builds the description of `cmd` (from `Args::command()`).
pub fn describe(
    cmd: &clap::Command,
    about: &About<'_>,
    extras: &[Extra],
) -> Result<Value, UnknownFlag> {
    let longs: Vec<&str> = cmd
        .get_arguments()
        .filter_map(clap::Arg::get_long)
        .collect();
    if let Some(e) = extras.iter().find(|e| !longs.contains(&e.flag)) {
        return Err(UnknownFlag(e.flag.to_owned()));
    }
    let parameters: Vec<Value> = cmd
        .get_arguments()
        .filter(|a| !a.is_hide_set())
        .filter_map(|a| a.get_long().map(|l| (a, l)))
        .filter(|(_, l)| !NOT_PARAMETERS.contains(l))
        .map(|(a, l)| parameter(a, l, extras.iter().find(|e| e.flag == l)))
        .collect();
    Ok(json!({
        "describe_version": DESCRIBE_VERSION,
        "name": cmd.get_name(),
        "version": cmd.get_version().unwrap_or_default().lines().next().unwrap_or_default(),
        "hardware": about.hardware,
        "status_version": about.status_version,
        "parameters": parameters,
        "outputs": about.outputs,
        "status": {"spectrum": about.spectrum, "constellation": about.constellation},
    }))
}

fn parameter(a: &clap::Arg, long: &str, extra: Option<&Extra>) -> Value {
    let mut p = Map::new();
    p.insert("flag".into(), json!(format!("--{long}")));
    let choices: Vec<String> = a
        .get_possible_values()
        .iter()
        .filter(|v| !v.is_hide_set())
        .map(|v| v.get_name().to_owned())
        .collect();
    let switch = matches!(a.get_action(), ArgAction::SetTrue | ArgAction::SetFalse);
    let ty = kind(a, switch, !choices.is_empty());
    p.insert("type".into(), json!(ty));
    if !switch && !choices.is_empty() {
        p.insert("choices".into(), json!(choices));
    }
    if let Some(e) = extra {
        for (k, v) in [("min", e.min), ("max", e.max), ("step", e.step)] {
            if let Some(v) = v {
                p.insert(k.into(), number(v));
            }
        }
        if let Some(u) = e.unit {
            p.insert("unit".into(), json!(u));
        }
    }
    let default = a.get_default_values().first().and_then(|d| d.to_str());
    if switch {
        // a switch is off unless clap sets a default, or it is a SetFalse (on unless given)
        let on = match default {
            Some(d) => d == "true",
            None => matches!(a.get_action(), ArgAction::SetFalse),
        };
        p.insert("default".into(), json!(on));
    } else if let Some(d) = default {
        let v = match ty {
            "integer" => d
                .parse::<i64>()
                .map(|v| json!(v))
                .or_else(|_| d.parse::<u64>().map(|v| json!(v)))
                .unwrap_or_else(|_| json!(d)),
            "number" => d.parse::<f64>().map_or_else(|_| json!(d), number),
            _ => json!(d),
        };
        // an empty text default means "none"
        if v != json!("") {
            p.insert("default".into(), v);
        }
    }
    p.insert("live".into(), json!(extra.is_some_and(|e| e.live)));
    let help = a.get_help().map(|h| h.to_string()).unwrap_or_default();
    // the first sentence, without its full stop
    let help = help
        .split(". ")
        .next()
        .unwrap_or_default()
        .trim_end_matches('.');
    p.insert("help".into(), json!(help));
    Value::Object(p)
}

fn kind(a: &clap::Arg, switch: bool, has_choices: bool) -> &'static str {
    if switch {
        return "switch";
    }
    if has_choices {
        return "choice";
    }
    let t = a.get_value_parser().type_id();
    if t == TypeId::of::<f64>() || t == TypeId::of::<f32>() {
        "number"
    } else if [
        TypeId::of::<u8>(),
        TypeId::of::<u16>(),
        TypeId::of::<u32>(),
        TypeId::of::<u64>(),
        TypeId::of::<i32>(),
        TypeId::of::<i64>(),
    ]
    .iter()
    .any(|i| t == *i)
    {
        "integer"
    } else if t == TypeId::of::<PathBuf>() {
        "path"
    } else if t == TypeId::of::<SocketAddr>() {
        "address"
    } else {
        "text"
    }
}

/// A whole number as a JSON integer, otherwise as a float.
fn number(v: f64) -> Value {
    if v.fract() == 0.0 && v.abs() < 9e15 {
        json!(v as i64)
    } else {
        json!(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::{CommandFactory, Parser, ValueEnum};

    #[derive(Clone, Copy, Debug, ValueEnum)]
    enum Mode {
        Auto,
        T,
    }

    #[derive(Parser)]
    #[command(name = "test-rx", version = "1.2.3\nsecond line")]
    struct Args {
        /// Channel centre in MHz.
        #[arg(long, default_value_t = 435.25)]
        freq: f64,
        /// Gain. More words.
        #[arg(long, default_value_t = 24)]
        vga: u32,
        /// Mode.
        #[arg(long, value_enum, default_value_t = Mode::Auto)]
        mode: Mode,
        /// Antenna power.
        #[arg(long)]
        bias_tee: bool,
        /// Out.
        #[arg(long)]
        udp: Option<SocketAddr>,
        /// File.
        #[arg(long)]
        ts_out: Option<PathBuf>,
        /// Serial.
        #[arg(long, default_value = "")]
        serial: String,
        /// Not a parameter.
        #[arg(long)]
        json: bool,
        /// Describe.
        #[arg(long)]
        describe: bool,
        /// Hidden alias target.
        #[arg(long, hide = true)]
        secret: bool,
        /// Off when given.
        #[arg(long, action = clap::ArgAction::SetFalse)]
        no_agc: bool,
        /// Big.
        #[arg(long, default_value_t = 18_000_000_000_000_000_001)]
        big: u64,
    }

    const ABOUT: About<'static> = About {
        hardware: "Test",
        status_version: 1,
        outputs: &["udp", "ts-out"],
        spectrum: true,
        constellation: false,
    };

    fn doc() -> Value {
        let extras = [
            Extra {
                flag: "freq",
                unit: Some("MHz"),
                min: Some(1.0),
                max: Some(6000.0),
                ..Extra::default()
            },
            Extra {
                flag: "vga",
                unit: Some("dB"),
                min: Some(0.0),
                max: Some(62.0),
                step: Some(2.0),
                ..Extra::default()
            },
        ];
        describe(&Args::command(), &ABOUT, &extras).expect("describe")
    }

    fn param(d: &Value, flag: &str) -> Value {
        d["parameters"]
            .as_array()
            .and_then(|ps| ps.iter().find(|p| p["flag"] == flag))
            .cloned()
            .unwrap_or(Value::Null)
    }

    #[test]
    fn header() {
        let d = doc();
        assert_eq!(d["describe_version"], 1);
        assert_eq!(d["name"], "test-rx");
        assert_eq!(d["version"], "1.2.3");
        assert_eq!(d["hardware"], "Test");
        assert_eq!(d["outputs"], json!(["udp", "ts-out"]));
        assert_eq!(
            d["status"],
            json!({"spectrum": true, "constellation": false})
        );
    }

    #[test]
    fn types_defaults_and_extras() {
        let d = doc();
        assert_eq!(
            param(&d, "--freq"),
            json!({"flag": "--freq", "type": "number", "unit": "MHz", "min": 1, "max": 6000,
                   "default": 435.25, "live": false, "help": "Channel centre in MHz"})
        );
        assert_eq!(param(&d, "--vga")["type"], "integer");
        assert_eq!(param(&d, "--vga")["default"], 24);
        assert_eq!(param(&d, "--vga")["step"], 2);
        assert_eq!(param(&d, "--vga")["help"], "Gain");
        assert_eq!(param(&d, "--mode")["type"], "choice");
        assert_eq!(param(&d, "--mode")["choices"], json!(["auto", "t"]));
        assert_eq!(param(&d, "--mode")["default"], "auto");
        assert_eq!(param(&d, "--bias-tee")["type"], "switch");
        assert_eq!(param(&d, "--bias-tee")["default"], false);
        assert_eq!(param(&d, "--no-agc")["default"], true);
        assert_eq!(param(&d, "--big")["default"], 18_000_000_000_000_000_001u64);
        assert_eq!(param(&d, "--udp")["type"], "address");
        assert_eq!(param(&d, "--ts-out")["type"], "path");
        assert!(param(&d, "--udp").get("default").is_none());
        assert_eq!(param(&d, "--serial")["type"], "text");
        assert!(param(&d, "--serial").get("default").is_none());
    }

    #[test]
    fn leaves_out_what_is_not_a_parameter() {
        let d = doc();
        for flag in ["--json", "--describe", "--help", "--version", "--secret"] {
            assert_eq!(param(&d, flag), Value::Null, "{flag}");
        }
    }

    #[test]
    fn an_extra_for_a_missing_flag_is_an_error() {
        let extras = [Extra {
            flag: "nope",
            ..Extra::default()
        }];
        assert_eq!(
            describe(&Args::command(), &ABOUT, &extras),
            Err(UnknownFlag("nope".into()))
        );
    }
}
