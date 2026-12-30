// SPDX-License-Identifier: GPL-3.0-or-later

//! LibreSDR/PlutoSky board receive path, for `datv-sdr-rx`.
//!
//! * [`rx`]: one `/stream.ts` reader (or UDP/RTP listener) per board feeding `datv-ts`,
//!   re-serving the TS over UDP, the board daemon's status, and the local status endpoint.
//!
//! Imported from `cpicoto/HiDesReceiver` (`rust/crates/datv-sdr`, receive half only); see the
//! README.

pub mod rx;
