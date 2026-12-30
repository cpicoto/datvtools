// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! RTL-SDR support for datvtools: a pure-Rust USB driver ([`device`] and [`r82xx`], ported from
//! librtlsdr) and the DVB-T / DVB-T2 receiver on top of it ([`receiver`]), which is the receive
//! chain of `datv-hackrf` with an RTL-SDR as its input.

pub mod agc;
pub mod device;
pub mod r82xx;
pub mod receiver;

pub use device::{list, RtlError, RtlInfo, RtlSdr};
pub use receiver::{RtlReceiver, RtlSettings, RtlStatus, MAX_BANDWIDTH_MHZ, SAMPLE_RATE};
