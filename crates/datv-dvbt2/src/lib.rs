// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto; Kristijonas Adomaitis and OnAir contributors
// Based on OnAir by Kristijonas Adomaitis - https://on-air.dev

//! DVB-T2 (EN 302 755) receiver for datvtools, for the signals the WW7ATS DVB-T2 firmware
//! sends: 2K FFT, SISO, one PLP of TS, 16200-bit FEC frames, T2-Base and T2-Lite, every
//! constellation (rotated or not), code rate, 2K guard interval and pilot pattern, with or
//! without time interleaving, 1 to 8 MHz and the narrow channels of 62.5 to 667 kHz.
//!
//! The coding and framing are a port of the DVB-T2 code of tezuka_fw (cpicoto, branch
//! `feat/plutoskyr2-dvbt`: `app/dvbt/src/dvbt2_frame.h`, `dvbt2_tx.cpp`, `dvbt2_rx.cpp`) and of
//! the T2 library it uses (`app/zynqrx`, from OnAir's `core/src/t2/t2fec.cpp`, with tables from
//! gr-dvbt2 by Ron Economos). The receive front end, which tezuka_fw has in its FPGA, is done
//! here in software.
//!
//! * [`rx::Dvbt2Receiver`] — samples at the native rate in, 188-byte packets out.
//! * [`frontend::T2FrontEnd`] — radio rate to the native rate (any ratio, for 1.7 MHz).
//! * [`gen::Generator`] — a modulator for the tests, equal to tezuka_fw's transmitter.
//!
//! Licence: GPL-3.0-or-later. The parts from OnAir carry its additional attribution terms
//! (section 7(b)), the same as `datv-dvbt`: see [`datv_dvbt::ATTRIBUTION`].

#![allow(clippy::needless_range_loop)]

pub mod back;
pub mod fec;
pub mod frame;
pub mod frontend;
pub mod gen;
pub mod l1;
pub mod rx;
pub mod tables;

pub use frame::Cfg;
pub use rustfft::num_complex::Complex32;
pub use rx::{native_rate_hz, Dvbt2Receiver, T2Status};
