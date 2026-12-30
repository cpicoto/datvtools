// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Kristijonas Adomaitis and OnAir contributors
// Rust port for datvrepeater (C) 2026 cpicoto. Based on OnAir by Kristijonas Adomaitis - https://on-air.dev

//! DVB-T (EN 300 744) receiver for datvtools: a Rust port of the DVB-T demodulator of
//! [OnAir SDR](https://github.com/adswill/OnAir-SDR) (`core/src/dvbt/`, `core/src/t2/t2ofdm.cpp`
//! and the `onair_fec` crate).
//!
//! Licence: GPL-3.0-or-later with OnAir's additional attribution terms (section 7(b)). Programs
//! that contain this crate must show [`ATTRIBUTION`] and [`CONTRIBUTORS`] in their legal notices
//! (for a command-line program: `--version` / `--help`). The
//! `datv-hackrf-rx` program links this crate, and the whole workspace is GPL-3.0-or-later
//! (see `LICENSE` and `NOTICE.md` at the repository root and this crate's `ADDITIONAL-TERMS.md`).
//!
//! * [`frontend::FrontEnd`] — radio rate to the native OFDM rate, tuning offset removed.
//! * [`rx::DvbtReceiver`] — samples in, 188-byte transport packets out, with [`rx::RxStatus`].
//! * [`gen::Generator`] — a modulator for tests.

#![allow(clippy::needless_range_loop)]

pub mod coding;
pub mod fec;
pub mod frontend;
pub mod gen;
pub mod interp;
pub mod params;
mod pool;
pub mod rs;
pub mod rx;
pub mod tables;
pub mod viterbi;

pub use params::Params;
pub use rustfft::num_complex::Complex32;
pub use rx::{DvbtReceiver, RxStatus};

/// The attribution OnAir's licence terms require in the legal notices.
pub const ATTRIBUTION: &str = "Based on OnAir by Kristijonas Adomaitis - https://on-air.dev";
/// The contributors line OnAir's licence terms require next to the attribution.
pub const CONTRIBUTORS: &str =
    "OnAir contributors: https://github.com/adswill/OnAir-SDR/blob/main/CONTRIBUTORS.md";
