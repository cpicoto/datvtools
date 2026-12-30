// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2012-2014 Steve Markgraf <steve@steve-m.de>
// Copyright (C) 2012 Dimitri Stolnikov <horiz0n@gmx.net>
// Rust port (C) 2026 cpicoto

//! RTL-SDR driver of our own, over USB without librtlsdr: a port of librtlsdr 2.0.1's
//! `librtlsdr.c` (GPL-2.0-or-later) on the pure-Rust `nusb` crate instead of libusb.
//!
//! An RTL-SDR is an RTL2832U television chip whose demodulator is bypassed, and a tuner behind it
//! on an I2C bus. Registers of both go through vendor control requests; the samples come on bulk
//! endpoint 0x81 as unsigned 8-bit I/Q pairs.
//!
//! Only the Rafael Micro tuners ([`crate::r82xx`]) are supported, which every RTL-SDR sold in the
//! last ten years has. The others are recognised and refused by name.
//!
//! On Windows interface 0 must use the WinUSB driver (install it once with Zadig).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use nusb::transfer::{Bulk, ControlIn, ControlOut, ControlType, In, Recipient};
use nusb::MaybeFuture;

use crate::r82xx::{I2c, Model, R82xx, CHECK_VALUE, R820T_ADDR, R828D_ADDR, WIDEST_HZ};

/// The USB ids of RTL2832U sticks (librtlsdr's list).
pub const IDS: [(u16, u16); 42] = [
    (0x0bda, 0x2832),
    (0x0bda, 0x2838),
    (0x0413, 0x6680),
    (0x0413, 0x6f0f),
    (0x0458, 0x707f),
    (0x0ccd, 0x00a9),
    (0x0ccd, 0x00b3),
    (0x0ccd, 0x00b4),
    (0x0ccd, 0x00b5),
    (0x0ccd, 0x00b7),
    (0x0ccd, 0x00b8),
    (0x0ccd, 0x00b9),
    (0x0ccd, 0x00c0),
    (0x0ccd, 0x00c6),
    (0x0ccd, 0x00d3),
    (0x0ccd, 0x00d7),
    (0x0ccd, 0x00e0),
    (0x1554, 0x5020),
    (0x15f4, 0x0131),
    (0x15f4, 0x0133),
    (0x185b, 0x0620),
    (0x185b, 0x0650),
    (0x185b, 0x0680),
    (0x1b80, 0xd393),
    (0x1b80, 0xd394),
    (0x1b80, 0xd395),
    (0x1b80, 0xd397),
    (0x1b80, 0xd398),
    (0x1b80, 0xd39d),
    (0x1b80, 0xd3a4),
    (0x1b80, 0xd3a8),
    (0x1b80, 0xd3af),
    (0x1b80, 0xd3b0),
    (0x1d19, 0x1101),
    (0x1d19, 0x1102),
    (0x1d19, 0x1103),
    (0x1d19, 0x1104),
    (0x1f4d, 0xa803),
    (0x1f4d, 0xb803),
    (0x1f4d, 0xc803),
    (0x1f4d, 0xd286),
    (0x1f4d, 0xd803),
];

/// The RTL2832U's clock.
const XTAL_HZ: u32 = 28_800_000;
const RX_ENDPOINT: u8 = 0x81;
const CONTROL_TIMEOUT: Duration = Duration::from_millis(300);
/// 32 x 128 KiB in flight: 0.87 s of samples at 2.4 Msps.
const TRANSFER_COUNT: usize = 32;
const TRANSFER_BYTES: usize = 131_072;
/// Timeouts (500 ms each) or failed transfers in a row before the stream counts as lost.
const MAX_FAILED_TRANSFERS: u32 = 10;

// register blocks
const USB: u16 = 1;
const SYS: u16 = 2;
const IIC: u16 = 6;
// USB block
const USB_SYSCTL: u16 = 0x2000;
const USB_EPA_CTL: u16 = 0x2148;
const USB_EPA_MAXPKT: u16 = 0x2158;
// system block
const DEMOD_CTL: u16 = 0x3000;
const GPO: u16 = 0x3001;
const GPOE: u16 = 0x3003;
const GPD: u16 = 0x3004;
const DEMOD_CTL_1: u16 = 0x300b;
/// The pin that switches the antenna power on boards that have it.
const BIAS_TEE_PIN: u8 = 0;

/// Half of the resampler's symmetric low-pass filter, outer coefficients first.
const FIR: [i16; 16] = [
    -54, -36, -41, -40, -32, -14, 14, 53, 101, 156, 215, 273, 327, 372, 404, 421,
];

/// The other tuners there are: I2C address, register, its value under the mask, the mask, name.
const UNSUPPORTED: [(u8, u8, u8, u8, &str); 4] = [
    (0xc8, 0x02, 0x40, 0xff, "Elonics E4000"),
    (0xc6, 0x00, 0xa3, 0xff, "Fitipower FC0013"),
    (0xac, 0x01, 0x56, 0x7f, "FCI FC2580"),
    (0xc6, 0x00, 0xa1, 0xff, "Fitipower FC0012"),
];

/// Driver errors.
#[derive(Debug, thiserror::Error)]
pub enum RtlError {
    #[error("no RTL-SDR found{0}")]
    NotFound(String),
    #[error("cannot open the RTL-SDR: {0}{hint}", hint = OPEN_HINT)]
    Open(String),
    #[error("this RTL-SDR has a tuner that is not supported: {0}")]
    UnsupportedTuner(&'static str),
    #[error("USB: {0}")]
    Usb(String),
    #[error("the RTL-SDR's tuner {0}")]
    Tuner(String),
    #[error("{0}")]
    Settings(String),
}

const OPEN_HINT: &str = if cfg!(windows) {
    " (is another program using it? does its interface 0 have the WinUSB driver? See docs/USB-DRIVERS.md)"
} else {
    " (is another program using it? are you allowed to open it? See docs/USB-DRIVERS.md)"
};

impl From<nusb::Error> for RtlError {
    fn from(e: nusb::Error) -> Self {
        RtlError::Usb(e.to_string())
    }
}

impl From<nusb::transfer::TransferError> for RtlError {
    fn from(e: nusb::transfer::TransferError) -> Self {
        RtlError::Usb(e.to_string())
    }
}

/// One RTL-SDR seen on the bus.
#[derive(Debug, Clone, serde::Serialize)]
pub struct RtlInfo {
    pub serial: String,
    pub name: String,
    pub bus: String,
    pub vendor_id: u16,
    pub product_id: u16,
}

fn devices() -> Result<impl Iterator<Item = nusb::DeviceInfo>, RtlError> {
    Ok(nusb::list_devices()
        .wait()?
        .filter(|d| IDS.contains(&(d.vendor_id(), d.product_id()))))
}

/// Lists the connected RTL-SDRs.
pub fn list() -> Result<Vec<RtlInfo>, RtlError> {
    Ok(devices()?
        .map(|d| RtlInfo {
            serial: d.serial_number().unwrap_or_default().to_owned(),
            name: d.product_string().unwrap_or("RTL2832U").to_owned(),
            bus: format!("{:?}", d.bus_id()),
            vendor_id: d.vendor_id(),
            product_id: d.product_id(),
        })
        .collect())
}

/// Control requests to the RTL2832U.
trait Registers {
    fn write(&self, value: u16, index: u16, data: &[u8]) -> Result<(), RtlError>;
    fn read(&self, value: u16, index: u16, len: u16) -> Result<Vec<u8>, RtlError>;
}

impl Registers for nusb::Interface {
    fn write(&self, value: u16, index: u16, data: &[u8]) -> Result<(), RtlError> {
        self.control_out(
            ControlOut {
                control_type: ControlType::Vendor,
                recipient: Recipient::Device,
                request: 0,
                value,
                index,
                data,
            },
            CONTROL_TIMEOUT,
        )
        .wait()?;
        Ok(())
    }

    fn read(&self, value: u16, index: u16, length: u16) -> Result<Vec<u8>, RtlError> {
        Ok(self
            .control_in(
                ControlIn {
                    control_type: ControlType::Vendor,
                    recipient: Recipient::Device,
                    request: 0,
                    value,
                    index,
                    length,
                },
                CONTROL_TIMEOUT,
            )
            .wait()?)
    }
}

/// The RTL2832U.
struct Demod<R>(R);

impl<R: Registers> Demod<R> {
    fn set_reg(&self, block: u16, reg: u16, data: &[u8]) -> Result<(), RtlError> {
        self.0.write(reg, block << 8 | 0x10, data)
    }

    fn get_reg(&self, block: u16, reg: u16) -> Result<u8, RtlError> {
        let v = self.0.read(reg, block << 8, 1)?;
        v.first()
            .copied()
            .ok_or_else(|| RtlError::Usb("an empty answer".into()))
    }

    /// A register of the demodulator, on one of its pages.
    fn set(&self, page: u16, reg: u16, data: &[u8]) -> Result<(), RtlError> {
        self.0.write(reg << 8 | 0x20, 0x10 | page, data)?;
        // the write only takes effect with an access after it; what is read does not matter
        let _ = self.0.read(0x01 << 8 | 0x20, 0x0a, 1);
        Ok(())
    }

    /// Runs `f` with the way to the tuner's I2C bus open. It is closed otherwise, to keep the
    /// noise of the bus out of the tuner.
    fn with_tuner<T>(&self, f: impl FnOnce(&Self) -> Result<T, RtlError>) -> Result<T, RtlError> {
        self.set(1, 0x01, &[0x18])?;
        let r = f(self);
        let closed = self.set(1, 0x01, &[0x10]);
        let r = r?;
        closed.map(|()| r)
    }

    fn init(&self) -> Result<(), RtlError> {
        self.set_reg(USB, USB_SYSCTL, &[0x09])?;
        self.set_reg(USB, USB_EPA_MAXPKT, &[0x00, 0x02])?;
        self.set_reg(USB, USB_EPA_CTL, &[0x10, 0x02])?;
        // power on
        self.set_reg(SYS, DEMOD_CTL_1, &[0x22])?;
        self.set_reg(SYS, DEMOD_CTL, &[0xe8])?;
        self.reset()?;
        // no spectrum inversion, no adjacent channel rejection
        self.set(1, 0x15, &[0x00])?;
        self.set(1, 0x16, &[0x00, 0x00])?;
        for reg in 0x16..0x1c {
            self.set(1, reg, &[0x00])?;
        }
        for (reg, v) in (0x1c..).zip(fir_registers()) {
            self.set(1, reg, &[v])?;
        }
        // samples instead of television, no digital gain control
        self.set(0, 0x19, &[0x05])?;
        self.set(1, 0x93, &[0xf0])?;
        self.set(1, 0x94, &[0x0f])?;
        self.set(1, 0x11, &[0x00])?;
        self.set(1, 0x04, &[0x00])?;
        // no PID filter
        self.set(0, 0x61, &[0x60])?;
        self.set(0, 0x06, &[0x80])?;
        // no clock output
        self.set(0, 0x0d, &[0x83])?;
        // a tuner with an intermediate frequency on the I input, whose spectrum is inverted
        self.set(1, 0xb1, &[0x1a])?;
        self.set(0, 0x08, &[0x4d])?;
        self.set(1, 0x15, &[0x01])
    }

    fn reset(&self) -> Result<(), RtlError> {
        self.set(1, 0x01, &[0x14])?;
        self.set(1, 0x01, &[0x10])
    }

    fn set_if(&self, hz: u32) -> Result<(), RtlError> {
        let v = -((u64::from(hz) << 22) / u64::from(XTAL_HZ)).cast_signed();
        self.set(1, 0x19, &[(v >> 16) as u8 & 0x3f])?;
        self.set(1, 0x1a, &[(v >> 8) as u8])?;
        self.set(1, 0x1b, &[v as u8])
    }

    fn set_sample_rate(&self, hz: u32) -> Result<(), RtlError> {
        if !SAMPLE_RATES.iter().any(|r| r.contains(&hz)) {
            return Err(RtlError::Settings(format!(
                "an RTL-SDR has no sample rate of {hz} Hz"
            )));
        }
        let ratio = ((u64::from(XTAL_HZ) << 22) / u64::from(hz)) & 0x0fff_fffc;
        let r = (ratio as u32).to_be_bytes();
        self.set(1, 0x9f, &r[..2])?;
        self.set(1, 0xa1, &r[2..])?;
        // no correction of the clock: the demodulators follow it
        self.set(1, 0x3f, &[0])?;
        self.set(1, 0x3e, &[0])?;
        self.reset()
    }

    /// Which tuner answers. `product` is the USB product string.
    fn find_tuner(&self, product: &str) -> Result<Model, RtlError> {
        let probe = |addr: u8, reg: u8| -> Option<u8> {
            // a tuner that is not there does not answer
            self.i2c_write(addr, &[reg]).ok()?;
            self.i2c_read(addr, 1).ok()?.first().copied()
        };
        if probe(R820T_ADDR, 0) == Some(CHECK_VALUE) {
            return Ok(Model::R820T);
        }
        if probe(R828D_ADDR, 0) == Some(CHECK_VALUE) {
            return Ok(if product == "Blog V4" {
                Model::BlogV4
            } else {
                Model::R828D
            });
        }
        let other = UNSUPPORTED
            .iter()
            .find(|&&(addr, reg, value, mask, _)| {
                probe(addr, reg).is_some_and(|v| v & mask == value)
            })
            .map_or("unknown", |t| t.4);
        Err(RtlError::UnsupportedTuner(other))
    }

    /// Lets the samples flow, starting with new ones; or stops them.
    fn stream(&self, on: bool) -> Result<(), RtlError> {
        self.set_reg(USB, USB_EPA_CTL, &[0x10, 0x02])?;
        if on {
            self.set_reg(USB, USB_EPA_CTL, &[0x00, 0x00])?;
        }
        Ok(())
    }
}

impl<R: Registers> I2c for Demod<R> {
    fn i2c_write(&self, addr: u8, data: &[u8]) -> Result<(), RtlError> {
        self.set_reg(IIC, addr.into(), data)
    }

    fn i2c_read(&self, addr: u8, len: usize) -> Result<Vec<u8>, RtlError> {
        self.0.read(addr.into(), IIC << 8, len as u16)
    }

    fn set_gpio(&self, pin: u8, on: bool) -> Result<(), RtlError> {
        let bit = 1 << pin;
        let v = self.get_reg(SYS, GPD)?;
        self.set_reg(SYS, GPD, &[v & !bit])?;
        let v = self.get_reg(SYS, GPOE)?;
        self.set_reg(SYS, GPOE, &[v | bit])?;
        let v = self.get_reg(SYS, GPO)?;
        self.set_reg(SYS, GPO, &[if on { v | bit } else { v & !bit }])
    }
}

/// The filter's coefficients as the registers hold them: 8 of 8 bits, then 8 of 12.
fn fir_registers() -> impl Iterator<Item = u8> {
    let narrow = FIR[..8].iter().map(|&v| v as u8);
    let wide = FIR[8..].chunks_exact(2).flat_map(|p| {
        let (a, b) = (p[0], p[1]);
        [
            (a >> 4) as u8,
            (a << 4) as u8 | (b >> 8) as u8 & 0x0f,
            b as u8,
        ]
    });
    narrow.chain(wide)
}

/// The sample rates that the resampler makes, Hz.
const SAMPLE_RATES: [std::ops::RangeInclusive<u32>; 2] = [225_001..=300_000, 900_001..=3_200_000];

/// Tuning and gain settings.
#[derive(Debug, Clone, PartialEq)]
pub struct Tune {
    /// Radio centre frequency (Hz).
    pub freq_hz: u64,
    /// Sample rate, Hz.
    pub rate_hz: u32,
    /// Tuner gain, dB.
    pub gain_db: f64,
    /// Antenna power (bias tee) on boards that have it.
    pub bias_tee: bool,
}

/// An open RTL-SDR.
pub struct RtlSdr {
    demod: Demod<nusb::Interface>,
    tuner: R82xx,
    serial: String,
    product: String,
    bias: bool,
}

impl RtlSdr {
    /// Opens the first RTL-SDR, or the one whose serial number ends with `serial`.
    pub fn open(serial: Option<&str>) -> Result<Self, RtlError> {
        let want = serial.map(str::trim).filter(|s| !s.is_empty());
        let info = devices()?
            .find(|d| {
                want.is_none_or(|w| {
                    d.serial_number().is_some_and(|sn| {
                        sn.to_ascii_lowercase().ends_with(&w.to_ascii_lowercase())
                    })
                })
            })
            .ok_or_else(|| {
                RtlError::NotFound(match want {
                    Some(w) => format!(" with serial ...{w}"),
                    None => String::new(),
                })
            })?;
        let failed = |e: nusb::Error| RtlError::Open(e.to_string());
        let dev = info.open().wait().map_err(failed)?;
        // Linux's television driver takes these sticks: it has to let go
        #[cfg(target_os = "linux")]
        let iface = dev.detach_and_claim_interface(0).wait().map_err(failed)?;
        #[cfg(not(target_os = "linux"))]
        let iface = dev.claim_interface(0).wait().map_err(failed)?;
        let product = info.product_string().unwrap_or("RTL2832U").to_owned();
        let demod = Demod(iface);
        // a stick left in a bad state by another program may refuse the first request
        if demod.set_reg(USB, USB_SYSCTL, &[0x09]).is_err() {
            std::thread::sleep(Duration::from_millis(50));
        }
        demod.init()?;
        let tuner = demod.with_tuner(|d| R82xx::new(d, d.find_tuner(&product)?))?;
        Ok(Self {
            demod,
            tuner,
            serial: info.serial_number().unwrap_or_default().to_owned(),
            product,
            bias: false,
        })
    }

    /// Serial number.
    pub fn serial(&self) -> &str {
        &self.serial
    }

    /// USB product name.
    pub fn product(&self) -> &str {
        &self.product
    }

    /// Name of the tuner.
    pub fn tuner(&self) -> &'static str {
        self.tuner.model().name()
    }

    /// Applies every setting. Returns the gain set: the tuner has steps.
    pub fn apply(&mut self, t: &Tune) -> Result<f64, RtlError> {
        self.demod.set_sample_rate(t.rate_hz)?;
        let tuner = &mut self.tuner;
        let (if_hz, gain) = self.demod.with_tuner(|d| {
            let if_hz = tuner.set_bandwidth(d, t.rate_hz.min(WIDEST_HZ))?;
            tuner.set_freq(d, t.freq_hz)?;
            Ok((if_hz, tuner.set_gain(d, t.gain_db)?))
        })?;
        self.demod.set_if(if_hz)?;
        // Always sent: a previous program (or a crash) may have left antenna power on. Marked on
        // before the request, which may reach the radio and still fail.
        self.bias |= t.bias_tee;
        self.demod.set_gpio(BIAS_TEE_PIN, t.bias_tee)?;
        self.bias = t.bias_tee;
        Ok(gain)
    }

    /// Sets the gain nearest to `db`, also while receiving, and returns it.
    fn set_gain(&mut self, db: f64) -> Result<f64, RtlError> {
        let tuner = &mut self.tuner;
        self.demod.with_tuner(|d| tuner.set_gain(d, db))
    }

    /// Tunes to another frequency, also while receiving.
    fn set_freq(&mut self, hz: u64) -> Result<(), RtlError> {
        let tuner = &mut self.tuner;
        self.demod.with_tuner(|d| tuner.set_freq(d, hz))
    }

    /// Starts receiving: `sink` gets every USB transfer's samples as signed 8-bit I/Q, on the
    /// reader thread (it must not block). The stream stops when the returned [`RxStream`] is
    /// dropped.
    pub fn start_rx<F>(self, mut sink: F) -> Result<RxStream, RtlError>
    where
        F: FnMut(Vec<u8>) + Send + 'static,
    {
        let mut ep = self.demod.0.endpoint::<Bulk, In>(RX_ENDPOINT)?;
        self.demod.stream(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let errors = Arc::new(AtomicU64::new(0));
        let lost = Arc::new(AtomicBool::new(false));
        let (stop2, errors2, lost2) = (stop.clone(), errors.clone(), lost.clone());
        let thread = std::thread::Builder::new()
            .name("rtlsdr-usb".into())
            .spawn(move || {
                while ep.pending() < TRANSFER_COUNT {
                    let b = ep.allocate(TRANSFER_BYTES);
                    ep.submit(b);
                }
                let mut failures = 0u32;
                while !stop2.load(Ordering::Relaxed) {
                    let done = ep.wait_next_complete(Duration::from_millis(500));
                    let gone = match &done {
                        Some(c) => match c.status {
                            Ok(()) => {
                                failures = 0;
                                let whole = c.actual_len.min(c.buffer.len()) & !1;
                                // unsigned to signed
                                sink(c.buffer[..whole].iter().map(|b| b ^ 0x80).collect());
                                false
                            }
                            Err(nusb::transfer::TransferError::Disconnected) => true,
                            Err(_) => {
                                errors2.fetch_add(1, Ordering::Relaxed);
                                failures += 1;
                                false
                            }
                        },
                        None => {
                            failures += 1;
                            false
                        }
                    };
                    if gone || failures >= MAX_FAILED_TRANSFERS {
                        lost2.store(true, Ordering::Relaxed);
                        break;
                    }
                    if let Some(c) = done {
                        let mut b = c.buffer;
                        b.clear();
                        ep.submit(b);
                    }
                }
                ep.cancel_all();
                while ep.pending() > 0 {
                    if ep.wait_next_complete(Duration::from_millis(200)).is_none() {
                        break;
                    }
                }
            })
            .map_err(|e| RtlError::Usb(e.to_string()))?;
        Ok(RxStream {
            dev: Some(self),
            stop,
            errors,
            lost,
            thread: Some(thread),
        })
    }
}

/// A radio that is closed for any reason, a failed start included, stops receiving and turns
/// the antenna power off.
impl Drop for RtlSdr {
    fn drop(&mut self) {
        if self.bias {
            let _ = self.demod.set_gpio(BIAS_TEE_PIN, false);
        }
        let _ = self.demod.stream(false);
        let tuner = &mut self.tuner;
        let _ = self.demod.with_tuner(|d| tuner.standby(d));
        // power off
        let _ = self.demod.set_reg(SYS, DEMOD_CTL, &[0x20]);
    }
}

/// A running receive stream.
pub struct RxStream {
    dev: Option<RtlSdr>,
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

    /// Sets the gain nearest to `db` and returns it. The samples change within one transfer.
    pub fn set_gain(&mut self, db: f64) -> Result<f64, RtlError> {
        self.dev
            .as_mut()
            .ok_or_else(|| RtlError::Usb("the radio is closed".into()))?
            .set_gain(db)
    }

    /// Tunes to another frequency. The samples change within a few transfers.
    pub fn set_freq(&mut self, hz: u64) -> Result<(), RtlError> {
        self.dev
            .as_mut()
            .ok_or_else(|| RtlError::Usb("the radio is closed".into()))?
            .set_freq(hz)
    }

    fn join(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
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
}

impl Drop for RxStream {
    fn drop(&mut self) {
        self.join();
        // closing the radio stops it and turns the antenna power off
        drop(self.dev.take());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::r82xx::tests::Chip;
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;

    /// An RTL2832U with a tuner on its I2C bus, which only answers with the way to it open.
    struct Sim {
        tuner: Chip,
        /// Demodulator registers by page and number, and those of the other blocks.
        demod: RefCell<HashMap<(u16, u16), Vec<u8>>>,
        sys: RefCell<HashMap<u16, u8>>,
        open: Cell<bool>,
    }

    impl Sim {
        fn new(addr: u8, xtal: u32) -> Self {
            Self {
                tuner: Chip::new(addr, xtal),
                demod: RefCell::default(),
                sys: RefCell::default(),
                open: Cell::new(false),
            }
        }
        fn demod(&self, page: u16, reg: u16) -> Vec<u8> {
            self.demod.borrow()[&(page, reg)].clone()
        }
    }

    impl Registers for Sim {
        fn write(&self, value: u16, index: u16, data: &[u8]) -> Result<(), RtlError> {
            assert_eq!(index & 0x10, 0x10, "a write");
            match index >> 8 {
                0 => {
                    assert_eq!(value & 0xff, 0x20);
                    let (page, reg) = (index & 0x0f, value >> 8);
                    if (page, reg) == (1, 1) {
                        self.open.set(data[0] & 0x08 != 0);
                    }
                    self.demod.borrow_mut().insert((page, reg), data.to_vec());
                    Ok(())
                }
                IIC => {
                    assert!(self.open.get(), "I2C with the way to the tuner closed");
                    self.tuner.i2c_write(value as u8, data)
                }
                _ => {
                    self.sys.borrow_mut().insert(value, data[0]);
                    Ok(())
                }
            }
        }
        fn read(&self, value: u16, index: u16, len: u16) -> Result<Vec<u8>, RtlError> {
            match index >> 8 {
                0 => Ok(vec![0; len.into()]),
                IIC => self.tuner.i2c_read(value as u8, len.into()),
                _ => Ok(vec![self.sys.borrow().get(&value).copied().unwrap_or(0)]),
            }
        }
    }

    #[test]
    fn finds_the_tuner() {
        for (addr, product, want) in [
            (R820T_ADDR, "RTL2838UHIDIR", Model::R820T),
            (R828D_ADDR, "RTL2838UHIDIR", Model::R828D),
            (R828D_ADDR, "Blog V4", Model::BlogV4),
        ] {
            let d = Demod(Sim::new(addr, XTAL_HZ));
            d.init().expect("init");
            let found = d.with_tuner(|d| d.find_tuner(product)).expect("tuner");
            assert_eq!(found, want);
            assert!(!d.0.open.get(), "the way to the tuner is closed again");
        }
        let d = Demod(Sim::new(0x10, XTAL_HZ));
        let e = d.with_tuner(|d| d.find_tuner("")).expect_err("no tuner");
        assert!(matches!(e, RtlError::UnsupportedTuner("unknown")), "{e}");
        assert!(!d.0.open.get());
    }

    #[test]
    fn rate_and_intermediate_frequency() {
        let d = Demod(Sim::new(R820T_ADDR, XTAL_HZ));
        // 28.8 / 2.4 = 12 exactly
        d.set_sample_rate(2_400_000).expect("rate");
        assert_eq!(d.0.demod(1, 0x9f), [0x03, 0x00]);
        assert_eq!(d.0.demod(1, 0xa1), [0x00, 0x00]);
        for hz in [0, 225_000, 500_000, 3_200_001] {
            let e = d.set_sample_rate(hz).expect_err("no such rate");
            assert!(matches!(e, RtlError::Settings(_)), "{e}");
        }
        // -1.815 MHz of 28.8, in 22 bits
        d.set_if(1_815_000).expect("IF");
        let v = [0x19, 0x1a, 0x1b].map(|r| d.0.demod(1, r)[0]);
        let v = i32::from_be_bytes([0, v[0] | 0xc0, v[1], v[2]]) - (1 << 24);
        let hz = f64::from(v) * 28.8e6 / 4_194_304.0;
        assert!((hz + 1_815_000.0).abs() < 7.0, "{hz}");
    }

    #[test]
    fn filter_registers() {
        let r: Vec<u8> = fir_registers().collect();
        // as librtlsdr packs them
        let want = [
            0xca, 0xdc, 0xd7, 0xd8, 0xe0, 0xf2, 0x0e, 0x35, 0x06, 0x50, 0x9c, 0x0d, 0x71, 0x11,
            0x14, 0x71, 0x74, 0x19, 0x41, 0xa5,
        ];
        assert_eq!(r, want);
    }

    #[test]
    fn the_antenna_power_pin() {
        let d = Demod(Sim::new(R820T_ADDR, XTAL_HZ));
        d.0.sys.borrow_mut().extend([(GPD, 0x1f), (GPO, 0x30)]);
        d.set_gpio(BIAS_TEE_PIN, true).expect("on");
        let reg = |r| d.0.sys.borrow()[&r];
        assert_eq!((reg(GPD), reg(GPOE), reg(GPO)), (0x1e, 0x01, 0x31));
        d.set_gpio(BIAS_TEE_PIN, false).expect("off");
        assert_eq!(reg(GPO), 0x30);
    }
}
