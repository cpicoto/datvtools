// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto (datvrepeater). HackRF driver ported from OnAir by Kristijonas Adomaitis - https://on-air.dev

//! HackRF One support for datvtools: a pure-Rust USB driver ([`device`], a port of OnAir's
//! `hackrf_usb.cpp`) and a DVB-T receiver on top of it ([`receiver::HackRfDvbt`]) that turns the
//! 2 MHz amateur DVB-T channel on 435.25 MHz (or any 1-8 MHz channel) into a transport stream.
//! The receiver also runs on other radios, each an [`Input`].

pub mod auto;
pub mod detect;
pub mod device;
pub mod program;
pub mod receiver;
pub mod spectrum;
pub mod status;

/// The analogue receiver, for its settings.
pub use datv_atv as atv;

pub use auto::{Capture, FileInput, Input, Samples};
pub use detect::{detect, Candidate, Signal, SignalFinder};
pub use device::{list, HackRf, HackRfError, HackRfInfo, Tune};
pub use receiver::{
    bandwidth_ok, would_overwrite, AtvFields, AtvOptions, HackRfDvbt, HackRfSettings, HackRfStatus,
    IqFormat, Source, Standard, TsSink, Wanted,
};
pub use spectrum::{Spectrum, SpectrumAnalyzer};
pub use status::Status;
