// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Kristijonas Adomaitis and OnAir contributors
// Rust port for datvrepeater (C) 2026 cpicoto. Based on OnAir by Kristijonas Adomaitis - https://on-air.dev

//! HackRF driver of our own, over USB without libhackrf (port of OnAir's
//! `core/src/source/hackrf_usb.cpp`, on the pure-Rust `nusb` crate instead of libusb).
//!
//! Everything except the samples goes through vendor control requests on endpoint 0 (tuning,
//! gains, sample rate, filter, amplifier, receive on/off); the samples come on bulk endpoint 0x81
//! as signed 8-bit I/Q pairs. The requests are those of the open-source HackRF firmware
//! (`firmware/common/usb_request.h`, `host/libhackrf`).
//!
//! On Windows the HackRF must use the WinUSB driver (install it once with Zadig).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use nusb::transfer::{Bulk, ControlIn, ControlOut, ControlType, In, Recipient};
use nusb::MaybeFuture;

/// HackRF USB vendor id.
pub const VID: u16 = 0x1d50;
/// One / Pro, Jawbreaker, rad1o.
pub const PIDS: [u16; 3] = [0x6089, 0x604b, 0xcc15];

const SET_TRANSCEIVER_MODE: u8 = 1;
const SAMPLE_RATE_SET: u8 = 6;
const BASEBAND_FILTER_SET: u8 = 7;
const BOARD_ID_READ: u8 = 14;
const VERSION_STRING_READ: u8 = 15;
const SET_FREQ: u8 = 16;
const AMP_ENABLE: u8 = 17;
const SET_LNA_GAIN: u8 = 19;
const SET_VGA_GAIN: u8 = 20;
const ANTENNA_ENABLE: u8 = 23;
const RX_ENDPOINT: u8 = 0x81;
const CONTROL_TIMEOUT: Duration = Duration::from_millis(1000);
/// 32 x 256 KiB in flight: 0.46 s of samples at 9.14 Msps, 0.2 s at 20 Msps. While the reader
/// thread is held up, the HackRF itself can keep only a few milliseconds; what does not fit is
/// lost without a failed transfer or a count. Linux allows 16 MiB for all USB devices together.
const TRANSFER_COUNT: usize = 32;
const TRANSFER_BYTES: usize = 262_144;
/// Timeouts (500 ms each) or failed transfers in a row before the stream counts as lost.
const MAX_FAILED_TRANSFERS: u32 = 10;

/// Widths of the MAX2837 baseband filter.
pub const FILTER_HZ: [u32; 16] = [
    1_750_000, 2_500_000, 3_500_000, 5_000_000, 5_500_000, 6_000_000, 7_000_000, 8_000_000,
    9_000_000, 10_000_000, 12_000_000, 14_000_000, 15_000_000, 20_000_000, 24_000_000, 28_000_000,
];

/// The smallest filter width at or above `wish_hz` (the widest when none is).
pub fn filter_above(wish_hz: f64) -> u32 {
    FILTER_HZ
        .iter()
        .copied()
        .find(|&f| f as f64 >= wish_hz)
        .unwrap_or(FILTER_HZ[FILTER_HZ.len() - 1])
}

/// Driver errors.
#[derive(Debug, thiserror::Error)]
pub enum HackRfError {
    #[error("no HackRF found{0}")]
    NotFound(String),
    #[error("USB: {0}")]
    Usb(String),
    #[error("the HackRF refused {0}")]
    Refused(&'static str),
    #[error("{0} is the IQ input file: recording there would destroy it")]
    OverwritesInput(String),
}

impl From<nusb::Error> for HackRfError {
    fn from(e: nusb::Error) -> Self {
        HackRfError::Usb(e.to_string())
    }
}

impl From<nusb::transfer::TransferError> for HackRfError {
    fn from(e: nusb::transfer::TransferError) -> Self {
        HackRfError::Usb(e.to_string())
    }
}

/// One HackRF seen on the bus.
#[derive(Debug, Clone, serde::Serialize)]
pub struct HackRfInfo {
    pub serial: String,
    pub product_id: u16,
    pub bus: String,
}

/// Lists the connected HackRFs.
pub fn list() -> Result<Vec<HackRfInfo>, HackRfError> {
    Ok(nusb::list_devices()
        .wait()?
        .filter(|d| d.vendor_id() == VID && PIDS.contains(&d.product_id()))
        .map(|d| HackRfInfo {
            serial: d.serial_number().unwrap_or_default().to_owned(),
            product_id: d.product_id(),
            bus: format!("{:?}", d.bus_id()),
        })
        .collect())
}

/// Board name of a board id (libhackrf's list).
pub fn board_name(id: i32) -> &'static str {
    match id {
        0 => "HackRF Jellybean",
        1 => "HackRF Jawbreaker",
        2 | 4 => "HackRF One",
        3 => "rad1o",
        5 => "HackRF Pro",
        _ => "HackRF",
    }
}

/// Tuning and gain settings.
#[derive(Debug, Clone, PartialEq)]
pub struct Tune {
    /// Radio centre frequency (Hz).
    pub freq_hz: u64,
    /// Sample rate as `rate_hz / divider` (e.g. 64e6 / 7 = 9.142857 Msps).
    pub rate_hz: u32,
    /// Sample rate divider.
    pub rate_div: u32,
    /// Baseband filter width (Hz, one of [`FILTER_HZ`]).
    pub filter_hz: u32,
    /// LNA (IF) gain 0..40 dB in 8 dB steps.
    pub lna_db: u32,
    /// VGA (baseband) gain 0..62 dB in 2 dB steps.
    pub vga_db: u32,
    /// The 14 dB RF amplifier.
    pub amp: bool,
    /// Antenna port power (bias tee) on boards that have it.
    pub bias_tee: bool,
}

/// An open HackRF.
pub struct HackRf {
    iface: nusb::Interface,
    board_id: i32,
    serial: String,
    version: String,
    bias: bool,
}

impl HackRf {
    /// Opens the first HackRF, or the one whose serial number ends with `serial`.
    pub fn open(serial: Option<&str>) -> Result<Self, HackRfError> {
        let want = serial.map(str::trim).filter(|s| !s.is_empty());
        let info = nusb::list_devices()
            .wait()?
            .filter(|d| d.vendor_id() == VID && PIDS.contains(&d.product_id()))
            .find(|d| {
                want.is_none_or(|w| {
                    d.serial_number().is_some_and(|sn| {
                        sn.to_ascii_lowercase().ends_with(&w.to_ascii_lowercase())
                    })
                })
            })
            .ok_or_else(|| {
                HackRfError::NotFound(match want {
                    Some(w) => format!(" with serial ...{w}"),
                    None => String::new(),
                })
            })?;
        let serial = info.serial_number().unwrap_or_default().to_owned();
        let dev = info.open().wait()?;
        #[cfg(target_os = "linux")]
        let iface = dev.detach_and_claim_interface(0).wait()?;
        #[cfg(not(target_os = "linux"))]
        let iface = dev.claim_interface(0).wait()?;
        let mut h = Self {
            iface,
            board_id: -1,
            serial,
            version: String::new(),
            bias: false,
        };
        h.board_id = h
            .read_in(BOARD_ID_READ, 0, 0, 1)
            .ok()
            .and_then(|v| v.first().copied())
            .map_or(-1, i32::from);
        h.version = h
            .read_in(VERSION_STRING_READ, 0, 0, 255)
            .map(|v| {
                String::from_utf8_lossy(&v)
                    .trim_end_matches('\0')
                    .to_owned()
            })
            .unwrap_or_default();
        Ok(h)
    }

    /// Board id (2/4 = HackRF One).
    pub fn board_id(&self) -> i32 {
        self.board_id
    }

    /// Serial number.
    pub fn serial(&self) -> &str {
        &self.serial
    }

    /// Firmware version string.
    pub fn firmware(&self) -> &str {
        &self.version
    }

    fn out(&self, request: u8, value: u16, index: u16, data: &[u8]) -> Result<(), HackRfError> {
        self.iface
            .control_out(
                ControlOut {
                    control_type: ControlType::Vendor,
                    recipient: Recipient::Device,
                    request,
                    value,
                    index,
                    data,
                },
                CONTROL_TIMEOUT,
            )
            .wait()?;
        Ok(())
    }

    fn read_in(
        &self,
        request: u8,
        value: u16,
        index: u16,
        length: u16,
    ) -> Result<Vec<u8>, HackRfError> {
        Ok(self
            .iface
            .control_in(
                ControlIn {
                    control_type: ControlType::Vendor,
                    recipient: Recipient::Device,
                    request,
                    value,
                    index,
                    length,
                },
                CONTROL_TIMEOUT,
            )
            .wait()?)
    }

    /// Applies every setting (the order of OnAir's `apply`).
    pub fn apply(&mut self, t: &Tune) -> Result<(), HackRfError> {
        let mut d = [0u8; 8];
        d[..4].copy_from_slice(&t.rate_hz.to_le_bytes());
        d[4..].copy_from_slice(&t.rate_div.max(1).to_le_bytes());
        self.out(SAMPLE_RATE_SET, 0, 0, &d)
            .map_err(|_| HackRfError::Refused("the sample rate"))?;
        self.out(
            BASEBAND_FILTER_SET,
            (t.filter_hz & 0xffff) as u16,
            (t.filter_hz >> 16) as u16,
            &[],
        )
        .map_err(|_| HackRfError::Refused("the baseband filter"))?;
        self.set_freq(t.freq_hz)?;
        self.set_gains(t.lna_db, t.vga_db, t.amp)?;
        // Always sent: a previous program (or a crash) may have left antenna power on.
        if matches!(self.board_id, 2 | 4 | 5) {
            // Marked on before the request: a request that fails or times out may still have
            // reached the radio, and the shutdown then turns the power off to be sure.
            self.bias |= t.bias_tee;
            self.out(ANTENNA_ENABLE, u16::from(t.bias_tee), 0, &[])
                .map_err(|_| HackRfError::Refused("the antenna power setting"))?;
            self.bias = t.bias_tee;
        }
        Ok(())
    }

    /// Tunes (Hz).
    pub fn set_freq(&self, hz: u64) -> Result<(), HackRfError> {
        let mut d = [0u8; 8];
        d[..4].copy_from_slice(&((hz / 1_000_000) as u32).to_le_bytes());
        d[4..].copy_from_slice(&((hz % 1_000_000) as u32).to_le_bytes());
        self.out(SET_FREQ, 0, 0, &d)
            .map_err(|_| HackRfError::Refused("the frequency"))
    }

    /// LNA 0..40 (8 dB steps), VGA 0..62 (2 dB steps), RF amplifier.
    pub fn set_gains(&self, lna_db: u32, vga_db: u32, amp: bool) -> Result<(), HackRfError> {
        let lna = (lna_db.min(40) & !7) as u16;
        let ok = self.read_in(SET_LNA_GAIN, 0, lna, 1)?;
        if ok.first().copied().unwrap_or(0) == 0 {
            return Err(HackRfError::Refused("the LNA gain"));
        }
        let vga = (vga_db.min(62) & !1) as u16;
        let ok = self.read_in(SET_VGA_GAIN, 0, vga, 1)?;
        if ok.first().copied().unwrap_or(0) == 0 {
            return Err(HackRfError::Refused("the VGA gain"));
        }
        self.out(AMP_ENABLE, u16::from(amp), 0, &[])
            .map_err(|_| HackRfError::Refused("the amplifier setting"))
    }

    /// Starts receiving: `sink` gets every USB transfer's signed 8-bit I/Q bytes, on the reader
    /// thread (it must not block). The stream stops when the returned [`RxStream`] is dropped.
    pub fn start_rx<F>(self, mut sink: F) -> Result<RxStream, HackRfError>
    where
        F: FnMut(&[u8]) + Send + 'static,
    {
        let mut ep = self.iface.endpoint::<Bulk, In>(RX_ENDPOINT)?;
        self.out(SET_TRANSCEIVER_MODE, 1, 0, &[])
            .map_err(|_| HackRfError::Refused("the command to start receiving"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let errors = Arc::new(AtomicU64::new(0));
        let lost = Arc::new(AtomicBool::new(false));
        let (stop2, errors2, lost2) = (stop.clone(), errors.clone(), lost.clone());
        let thread = std::thread::Builder::new()
            .name("hackrf-usb".into())
            .spawn(move || {
                while ep.pending() < TRANSFER_COUNT {
                    let b = ep.allocate(TRANSFER_BYTES);
                    ep.submit(b);
                }
                let mut consecutive = 0u32;
                while !stop2.load(Ordering::Relaxed) {
                    let Some(c) = ep.wait_next_complete(Duration::from_millis(500)) else {
                        consecutive += 1;
                        if consecutive >= MAX_FAILED_TRANSFERS {
                            lost2.store(true, Ordering::Relaxed);
                            break;
                        }
                        continue;
                    };
                    match c.status {
                        Ok(()) => {
                            consecutive = 0;
                            sink(&c.buffer[..c.actual_len.min(c.buffer.len())]);
                        }
                        Err(nusb::transfer::TransferError::Disconnected) => {
                            lost2.store(true, Ordering::Relaxed);
                            break;
                        }
                        Err(_) => {
                            errors2.fetch_add(1, Ordering::Relaxed);
                            // a stalled endpoint fails every transfer: give up like a timeout
                            consecutive += 1;
                            if consecutive >= MAX_FAILED_TRANSFERS {
                                lost2.store(true, Ordering::Relaxed);
                                break;
                            }
                        }
                    }
                    let mut b = c.buffer;
                    b.clear();
                    ep.submit(b);
                }
                ep.cancel_all();
                while ep.pending() > 0 {
                    if ep.wait_next_complete(Duration::from_millis(200)).is_none() {
                        break;
                    }
                }
            })
            .map_err(|e| HackRfError::Usb(e.to_string()))?;
        Ok(RxStream {
            dev: Some(self),
            stop,
            errors,
            lost,
            thread: Some(thread),
        })
    }

    fn shut(&mut self) {
        let _ = self.out(SET_TRANSCEIVER_MODE, 0, 0, &[]);
        if self.bias {
            let _ = self.out(ANTENNA_ENABLE, 0, 0, &[]);
            self.bias = false;
        }
    }
}

/// A radio that is closed for any reason, a failed start included, stops receiving and turns
/// the antenna power off.
impl Drop for HackRf {
    fn drop(&mut self) {
        self.shut();
    }
}

/// A running receive stream.
pub struct RxStream {
    dev: Option<HackRf>,
    stop: Arc<AtomicBool>,
    errors: Arc<AtomicU64>,
    lost: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl RxStream {
    /// Failed USB transfers so far.
    pub fn transfer_errors(&self) -> u64 {
        self.errors.load(Ordering::Relaxed)
    }

    /// The radio stopped answering or was unplugged.
    pub fn lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }

    /// A stream that has lost its radio, for tests without one.
    #[cfg(test)]
    pub(crate) fn lost_for_test() -> Self {
        Self {
            dev: None,
            stop: Arc::new(AtomicBool::new(false)),
            errors: Arc::new(AtomicU64::new(0)),
            lost: Arc::new(AtomicBool::new(true)),
            thread: None,
        }
    }

    /// Stops the stream and gives the radio back, with its antenna power as it is, to be set up
    /// and started again.
    pub fn into_device(mut self) -> Option<HackRf> {
        self.join();
        let dev = self.dev.take()?;
        let _ = dev.out(SET_TRANSCEIVER_MODE, 0, 0, &[]);
        Some(dev)
    }

    fn join(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }

    /// The device (for retuning while streaming).
    pub fn device(&self) -> Option<&HackRf> {
        self.dev.as_ref()
    }
}

impl Drop for RxStream {
    fn drop(&mut self) {
        self.join();
        // closing the radio stops it and turns the antenna power off
        drop(self.dev.take());
    }
}
