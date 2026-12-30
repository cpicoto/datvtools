// SPDX-License-Identifier: GPL-3.0-or-later
//! MPEG-TS parser: lock detection and SDT service name (port of `LibreSDR/TsStreamMonitor.cs`).
//!
//! Sans-io: callers feed byte slices with a monotonic timestamp and call [`TsMonitor::tick`]
//! periodically; the monitor returns [`TsEvent`]s and a [`TsStatus`] snapshot. No sockets,
//! threads or clocks in here.
//!
//! ```
//! use std::time::Duration;
//! use datv_ts::{TsEvent, TsMonitor};
//!
//! let mut ts = TsMonitor::new();
//! let null_packet = {
//!     let mut p = [0xFFu8; 188];
//!     p[..4].copy_from_slice(&[0x47, 0x1F, 0xFF, 0x10]);
//!     p
//! };
//! // Null packets alone never lock.
//! assert!(ts.feed(Duration::from_millis(0), &null_packet).is_empty());
//! assert!(!ts.status().locked);
//! assert!(ts.tick(Duration::from_millis(500)).iter().all(|e| !matches!(e, TsEvent::Unlocked { .. })));
//! ```

mod crc;
mod dvb_string;
mod monitor;
mod section;

#[cfg(test)]
mod tests;

pub use crc::{crc32_mpeg2, section_crc_valid};
pub use dvb_string::decode_dvb_string;
pub use monitor::{
    find_payload_start, ProgramInfo, StreamInfo, TsEvent, TsMonitor, TsStats, TsStatus,
    DEFAULT_LOCK_TIMEOUT, IDENTITY_CONFIRM_HOLD, STATUS_INTERVAL, SYNC_BYTE, TS_PACKET_SIZE,
};
