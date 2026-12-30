// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! The status line of docs/STATUS.md, for the receivers that keep what only their hardware has
//! under `hardware`.

use serde::Serialize;

use crate::detect::Signal;
use crate::receiver::HackRfStatus;
use crate::spectrum::Spectrum;

/// A status line; `H` holds the fields only one kind of hardware has.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Status<H> {
    pub status_version: u32,
    /// Seconds since the receiver started.
    pub t_s: f64,
    pub source: String,
    pub running: bool,
    pub error: String,
    pub frequency_mhz: f64,
    pub bandwidth_mhz: f64,
    pub standard: String,
    pub ts_locked: bool,
    pub tps: String,
    pub snr_db: f64,
    pub ts_mbps: f64,
    pub ok_packets: u64,
    pub bad_packets: u64,
    pub spectrum: Option<Spectrum>,
    pub signals: Vec<Signal>,
    pub hardware: H,
}

impl<H> Status<H> {
    /// From the status of the receive chain.
    pub fn new(s: HackRfStatus, t_s: f64, hardware: H) -> Self {
        Self {
            status_version: 1,
            t_s,
            source: s.source,
            running: s.running,
            error: s.error,
            frequency_mhz: s.frequency_mhz,
            bandwidth_mhz: s.bandwidth_mhz,
            standard: s.standard,
            ts_locked: s.ts_locked,
            tps: s.tps,
            snr_db: s.snr_db,
            ts_mbps: s.ts_mbps,
            ok_packets: s.ok_packets,
            bad_packets: s.bad_packets,
            spectrum: s.spectrum,
            signals: s.signals,
            hardware,
        }
    }
}
