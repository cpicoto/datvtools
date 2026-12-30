// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! Pluto+ and ADALM-Pluto support for datvtools: a client for the radio's IIO daemon over the
//! network ([`iiod`]), what a receiver needs of the radio ([`device`]), and the DVB-T / DVB-T2
//! receiver on top of it ([`receiver`]), which is the receive chain of `datv-hackrf` with a Pluto
//! as its input.
//!
//! Receive only: nothing here writes a setting of the transmitter.

pub mod device;
pub mod iiod;
pub mod receiver;

pub use device::{probe, PlutoInfo};
pub use iiod::PlutoError;
pub use receiver::{PlutoReceiver, PlutoSettings, PlutoStatus};
