// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2013 Mauro Carvalho Chehab <mchehab@redhat.com>
// Copyright (C) 2013 Steve Markgraf <steve@steve-m.de>
// Rust port (C) 2026 cpicoto

//! The Rafael Micro R820T, R820T2, R860 and R828D tuners: a port of librtlsdr 2.0.1's
//! `tuner_r82xx.c` (GPL-2.0-or-later), which comes from the Linux kernel's `r820t.c`.
//!
//! The tuner mixes the wanted frequency down to an intermediate frequency of about 2 MHz, which
//! the RTL2832U samples with one converter and mixes to 0 Hz digitally. So there is no DC spike
//! and no I/Q image in the middle of the band.
//!
//! One thing differs from librtlsdr: the PLL's fraction is computed in Hz, not in kHz, so the
//! radio is within half a step (at most 220 Hz) of the frequency asked for.

use crate::device::RtlError;

/// The I2C bus the tuner is on.
pub trait I2c {
    fn i2c_write(&self, addr: u8, data: &[u8]) -> Result<(), RtlError>;
    fn i2c_read(&self, addr: u8, len: usize) -> Result<Vec<u8>, RtlError>;
    /// Sets a pin of the RTL2832U as an output.
    fn set_gpio(&self, pin: u8, on: bool) -> Result<(), RtlError>;
}

/// Which tuner, on which board.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Model {
    /// R820T, R820T2 or R860: they answer alike.
    R820T,
    /// R828D with a 16 MHz crystal of its own and two inputs.
    R828D,
    /// The RTL-SDR Blog V4: an R828D on the RTL2832U's 28.8 MHz clock, with three switched inputs.
    BlogV4,
}

impl Model {
    pub fn name(self) -> &'static str {
        match self {
            Model::R820T => "R820T/R820T2",
            Model::R828D => "R828D",
            Model::BlogV4 => "R828D (RTL-SDR Blog V4)",
        }
    }

    fn address(self) -> u8 {
        match self {
            Model::R820T => R820T_ADDR,
            _ => R828D_ADDR,
        }
    }

    /// The tuner's crystal, Hz.
    fn xtal(self) -> u32 {
        match self {
            Model::R828D => 16_000_000,
            _ => 28_800_000,
        }
    }
}

pub const R820T_ADDR: u8 = 0x34;
pub const R828D_ADDR: u8 = 0x74;
/// What register 0 of either tuner reads (as sent, least significant bit first).
pub const CHECK_VALUE: u8 = 0x69;

/// The gains the tuner has with [`R82xx::set_gain`], in tenths of a dB, as measured by
/// librtlsdr's authors at 928 MHz.
pub const GAINS_DB10: [i32; 29] = [
    0, 9, 14, 27, 37, 77, 87, 125, 144, 157, 166, 197, 207, 229, 254, 280, 297, 328, 338, 364, 372,
    386, 402, 421, 434, 439, 445, 480, 496,
];

/// Gains below those, for signals that overload the converter even at 0 dB: the same with the IF
/// amplifier turned down. Tenths of a dB, by librtlsdr's table of its steps, and its setting.
const LOW_GAINS: [(i32, u8); 4] = [(-210, 0), (-158, 2), (-86, 4), (-27, 6)];
/// The lowest and the highest gain, dB.
pub const GAIN_DB: std::ops::RangeInclusive<f64> = -21.0..=49.6;

const SHADOW_START: u8 = 5;
/// Registers 0x05 to 0x1f after power on.
const INIT: [u8; 27] = [
    0x83, 0x32, 0x75, 0xc0, 0x40, 0xd6, 0x6c, 0xf5, 0x63, 0x75, 0x68, 0x6c, 0x83, 0x80, 0x00, 0x0f,
    0x00, 0xc0, 0x30, 0x48, 0xcc, 0x60, 0x00, 0x54, 0xae, 0x4a, 0xc0,
];
/// An I2C message holds the register number and up to this many values.
const MAX_VALUES: usize = 7;

/// The input filters from a frequency (MHz) on: open drain, RF mux and polyphase, tracking filter.
const RANGES: [(u32, u8, u8, u8); 21] = [
    (0, 0x08, 0x02, 0xdf),
    (50, 0x08, 0x02, 0xbe),
    (55, 0x08, 0x02, 0x8b),
    (60, 0x08, 0x02, 0x7b),
    (65, 0x08, 0x02, 0x69),
    (70, 0x08, 0x02, 0x58),
    (75, 0x00, 0x02, 0x44),
    (80, 0x00, 0x02, 0x44),
    (90, 0x00, 0x02, 0x34),
    (100, 0x00, 0x02, 0x34),
    (110, 0x00, 0x02, 0x24),
    (120, 0x00, 0x02, 0x24),
    (140, 0x00, 0x02, 0x14),
    (180, 0x00, 0x02, 0x13),
    (220, 0x00, 0x02, 0x13),
    (250, 0x00, 0x02, 0x11),
    (280, 0x00, 0x02, 0x00),
    (310, 0x00, 0x41, 0x00),
    (450, 0x00, 0x41, 0x00),
    (588, 0x00, 0x40, 0x00),
    (650, 0x00, 0x40, 0x00),
];

const LNA_STEPS: [i32; 16] = [0, 9, 13, 40, 38, 13, 31, 22, 26, 31, 26, 14, 19, 5, 35, 13];
const MIXER_STEPS: [i32; 16] = [0, 5, 10, 10, 19, 9, 10, 25, 17, 10, 8, 16, 13, 6, 3, -8];

const LOW_PASS_HZ: [u32; 10] = [
    1_700_000, 1_600_000, 1_550_000, 1_450_000, 1_200_000, 900_000, 700_000, 550_000, 450_000,
    350_000,
];
const HIGH_PASS_1_HZ: u32 = 350_000;
const HIGH_PASS_2_HZ: u32 = 380_000;
/// The widest filter of [`R82xx::set_bandwidth`].
pub const WIDEST_HZ: u32 = LOW_PASS_HZ[0] + HIGH_PASS_1_HZ + HIGH_PASS_2_HZ;

/// The PLL runs from here to twice here.
const VCO_MIN_HZ: u64 = 1_770_000_000;

/// The registers that make a frequency.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pll {
    /// The VCO's divider is `2 << div_num`.
    div_num: u8,
    nint: u32,
    /// In 65536ths.
    sdm: u16,
}

impl Pll {
    fn new(freq_hz: u64, xtal: u32) -> Option<Self> {
        let div_num = (0..=5).find(|n| {
            let vco = freq_hz * (2 << n);
            (VCO_MIN_HZ..2 * VCO_MIN_HZ).contains(&vco)
        })?;
        let two_ref = 2 * u64::from(xtal);
        // in 65536ths, rounded
        let ratio = (((freq_hz * (2 << div_num)) << 16) + two_ref / 2) / two_ref;
        Some(Self {
            div_num,
            nint: (ratio >> 16) as u32,
            sdm: ratio as u16,
        })
    }
}

/// A tuner that has been found on the bus.
pub struct R82xx {
    model: Model,
    /// Registers 0x05 to 0x1f as last written.
    regs: [u8; 27],
    if_hz: u32,
    input: Option<u8>,
}

impl R82xx {
    /// Sets the tuner's registers up and calibrates its filter.
    pub fn new(bus: &dyn I2c, model: Model) -> Result<Self, RtlError> {
        let mut t = Self {
            model,
            regs: INIT,
            if_hz: 3_570_000,
            input: None,
        };
        t.write(bus, SHADOW_START, &INIT)?;
        t.set_standard(bus)?;
        t.set_detectors(bus)?;
        Ok(t)
    }

    pub fn model(&self) -> Model {
        self.model
    }

    fn write(&mut self, bus: &dyn I2c, reg: u8, values: &[u8]) -> Result<(), RtlError> {
        let at = usize::from(reg - SHADOW_START);
        self.regs[at..at + values.len()].copy_from_slice(values);
        for (i, part) in values.chunks(MAX_VALUES).enumerate() {
            let mut m = vec![reg + (i * MAX_VALUES) as u8];
            m.extend_from_slice(part);
            bus.i2c_write(self.model.address(), &m)?;
        }
        Ok(())
    }

    fn set(&mut self, bus: &dyn I2c, reg: u8, value: u8) -> Result<(), RtlError> {
        self.write(bus, reg, &[value])
    }

    /// Changes the bits in `mask`.
    fn mask(&mut self, bus: &dyn I2c, reg: u8, value: u8, mask: u8) -> Result<(), RtlError> {
        let old = self.regs[usize::from(reg - SHADOW_START)];
        self.set(bus, reg, (old & !mask) | (value & mask))
    }

    /// The first `N` registers. The tuner sends them least significant bit first.
    fn read<const N: usize>(&self, bus: &dyn I2c) -> Result<[u8; N], RtlError> {
        bus.i2c_write(self.model.address(), &[0])?;
        let v = bus.i2c_read(self.model.address(), N)?;
        let v: [u8; N] = v
            .try_into()
            .map_err(|_| RtlError::Usb("a short answer from the tuner".into()))?;
        Ok(v.map(u8::reverse_bits))
    }

    fn set_mux(&mut self, bus: &dyn I2c, freq_hz: u64) -> Result<(), RtlError> {
        let mhz = freq_hz / 1_000_000;
        let k = RANGES.partition_point(|r| u64::from(r.0) <= mhz) - 1;
        let (_, open_drain, mux, tracking) = RANGES[k];
        self.mask(bus, 0x17, open_drain, 0x08)?;
        self.mask(bus, 0x1a, mux, 0xc3)?;
        self.set(bus, 0x1b, tracking)?;
        // no crystal load, high drive
        self.mask(bus, 0x10, 0x00, 0x0b)?;
        self.mask(bus, 0x08, 0x00, 0x3f)?;
        self.mask(bus, 0x09, 0x00, 0x3f)
    }

    /// Whether the PLL locked.
    fn set_pll(&mut self, bus: &dyn I2c, freq_hz: u64) -> Result<bool, RtlError> {
        let out_of_range =
            || RtlError::Tuner(format!("cannot make {:.3} MHz", freq_hz as f64 / 1e6));
        let pll = Pll::new(freq_hz, self.model.xtal()).ok_or_else(out_of_range)?;
        self.mask(bus, 0x10, 0x00, 0x10)?; // reference not halved
        self.mask(bus, 0x1a, 0x00, 0x0c)?; // autotune at 128 kHz
        self.mask(bus, 0x12, 0x80, 0xe0)?; // VCO current
        let vco_power_ref = if self.model == Model::R820T { 2 } else { 1 };
        let fine_tune = (self.read::<5>(bus)?[4] & 0x30) >> 4;
        let div = match fine_tune.cmp(&vco_power_ref) {
            std::cmp::Ordering::Greater => pll.div_num.saturating_sub(1),
            std::cmp::Ordering::Less => pll.div_num + 1,
            std::cmp::Ordering::Equal => pll.div_num,
        };
        self.mask(bus, 0x10, div << 5, 0xe0)?;
        if !(13..=128 / u32::from(vco_power_ref) - 1).contains(&pll.nint) {
            return Err(out_of_range());
        }
        let (ni, si) = ((pll.nint - 13) / 4, (pll.nint - 13) % 4);
        self.set(bus, 0x14, (ni + (si << 6)) as u8)?;
        // the fractional part, switched off when it is 0
        self.mask(bus, 0x12, if pll.sdm == 0 { 0x08 } else { 0x00 }, 0x08)?;
        self.set(bus, 0x16, (pll.sdm >> 8) as u8)?;
        self.set(bus, 0x15, pll.sdm as u8)?;
        for attempt in 0..2 {
            if self.read::<3>(bus)?[2] & 0x40 != 0 {
                self.mask(bus, 0x1a, 0x08, 0x08)?; // autotune at 8 kHz
                return Ok(true);
            }
            if attempt == 0 {
                self.mask(bus, 0x12, 0x60, 0xe0)?; // more VCO current
            }
        }
        Ok(false)
    }

    fn set_standard(&mut self, bus: &dyn I2c) -> Result<(), RtlError> {
        self.mask(bus, 0x0c, 0x00, 0x0f)?;
        self.mask(bus, 0x13, 49, 0x3f)?; // version
        self.mask(bus, 0x1d, 0x00, 0x38)?;
        // filter calibration
        let mut code = 0;
        for _ in 0..2 {
            self.mask(bus, 0x0b, 0x6b, 0x60)?;
            self.mask(bus, 0x0f, 0x04, 0x04)?; // calibration clock on
            self.mask(bus, 0x10, 0x00, 0x03)?;
            if !self.set_pll(bus, 56_000_000)? {
                return Err(RtlError::Tuner(
                    "did not lock to calibrate its filter".into(),
                ));
            }
            self.mask(bus, 0x0b, 0x10, 0x10)?; // start
            self.mask(bus, 0x0b, 0x00, 0x10)?; // stop
            self.mask(bus, 0x0f, 0x00, 0x04)?; // clock off
            code = self.read::<5>(bus)?[4] & 0x0f;
            if code != 0 && code != 0x0f {
                break;
            }
        }
        if code == 0x0f {
            code = 0;
        }
        self.mask(bus, 0x0a, 0x10 | code, 0x1f)?;
        self.mask(bus, 0x0b, 0x6b, 0xef)?;
        self.mask(bus, 0x07, 0x00, 0x80)?;
        self.mask(bus, 0x06, 0x10, 0x30)?;
        self.mask(bus, 0x1e, 0x60, 0x60)?;
        self.mask(bus, 0x05, 0x01, 0x80)?;
        self.mask(bus, 0x1f, 0x00, 0x80)?;
        self.mask(bus, 0x0f, 0x00, 0x80)?;
        self.mask(bus, 0x19, 0x60, 0x60)
    }

    /// The thresholds and speeds of the tuner's own gain control, those for DVB-T.
    fn set_detectors(&mut self, bus: &dyn I2c) -> Result<(), RtlError> {
        self.mask(bus, 0x1d, 0xe5, 0xc7)?;
        self.mask(bus, 0x1c, 0x24, 0xf8)?;
        self.set(bus, 0x0d, 0x53)?;
        self.set(bus, 0x0e, 0x75)?;
        self.mask(bus, 0x05, 0x00, 0x60)?;
        self.mask(bus, 0x06, 0x00, 0x08)?;
        self.mask(bus, 0x11, 0x38, 0x38)?;
        self.mask(bus, 0x17, 0x30, 0x30)?;
        self.mask(bus, 0x0a, 0x40, 0x60)?;
        self.mask(bus, 0x1d, 0x00, 0x38)?;
        self.mask(bus, 0x1c, 0x00, 0x04)?;
        self.mask(bus, 0x06, 0x00, 0x40)?;
        self.mask(bus, 0x1a, 0x30, 0x30)?;
        self.mask(bus, 0x1d, 0x18, 0x38)?;
        self.mask(bus, 0x1c, 0x24, 0x04)?;
        self.mask(bus, 0x1e, 14, 0x1f)?;
        self.mask(bus, 0x1a, 0x20, 0x30)
    }

    /// Sets the IF filter to the narrowest one for `hz` (at most [`WIDEST_HZ`]) and returns the
    /// intermediate frequency its middle is at. Tune afterwards.
    pub fn set_bandwidth(&mut self, bus: &dyn I2c, hz: u32) -> Result<u32, RtlError> {
        let mut left = hz.min(WIDEST_HZ);
        let mut reg = 0x80;
        let mut if_hz = 2_300_000;
        let mut real = 0;
        if left > LOW_PASS_HZ[0] + HIGH_PASS_1_HZ {
            left -= HIGH_PASS_2_HZ;
            if_hz += HIGH_PASS_2_HZ;
            real += HIGH_PASS_2_HZ;
        } else {
            reg |= 0x20;
        }
        if left > LOW_PASS_HZ[0] {
            left -= HIGH_PASS_1_HZ;
            if_hz += HIGH_PASS_1_HZ;
            real += HIGH_PASS_1_HZ;
        } else {
            reg |= 0x40;
        }
        let i = LOW_PASS_HZ.iter().rposition(|&f| f >= left).unwrap_or(0);
        reg |= 15 - i as u8;
        real += LOW_PASS_HZ[i];
        self.mask(bus, 0x0a, 0x00, 0x10)?;
        self.mask(bus, 0x0b, reg, 0xef)?;
        self.if_hz = if_hz - real / 2;
        Ok(self.if_hz)
    }

    /// Tunes.
    pub fn set_freq(&mut self, bus: &dyn I2c, hz: u64) -> Result<(), RtlError> {
        let lo = hz + u64::from(self.if_hz);
        self.set_mux(bus, lo)?;
        if !self.set_pll(bus, lo)? {
            return Err(RtlError::Tuner(format!(
                "did not lock at {:.3} MHz",
                hz as f64 / 1e6
            )));
        }
        match self.model {
            Model::R820T => Ok(()),
            Model::R828D => {
                // where librtlsdr found both inputs' noise floors level
                let input = if hz > 345_000_000 { 0x00 } else { 0x60 };
                if self.input != Some(input) {
                    self.mask(bus, 0x05, input, 0x60)?;
                    self.input = Some(input);
                }
                Ok(())
            }
            Model::BlogV4 => {
                // the broadcast notch filters are off inside their own bands only
                let mhz = hz as f64 / 1e6;
                let in_notch =
                    mhz <= 2.2 || (85.0..=112.0).contains(&mhz) || (172.0..=242.0).contains(&mhz);
                self.mask(bus, 0x17, if in_notch { 0x00 } else { 0x08 }, 0x08)?;
                // VHF on cable 1, UHF on air; the HF input (cable 2, upconverted) is not used
                let input = if hz < 250_000_000 { 0x60 } else { 0x00 };
                if self.input != Some(input) {
                    self.mask(bus, 0x06, 0x00, 0x08)?;
                    bus.set_gpio(5, true)?;
                    self.mask(bus, 0x05, input, 0x60)?;
                    self.input = Some(input);
                }
                Ok(())
            }
        }
    }

    /// Sets the gain nearest to `gain_db` and returns it. The tuner's own gain control is not
    /// used: it overloads the converter on a strong signal.
    pub fn set_gain(&mut self, bus: &dyn I2c, gain_db: f64) -> Result<f64, RtlError> {
        let gain = nearest_gain(gain_db);
        self.mask(bus, 0x05, 0x10, 0x10)?;
        self.mask(bus, 0x07, 0x00, 0x10)?;
        // IF gain: 16.3 dB, and less for the gains below 0
        let if_gain = LOW_GAINS.iter().find(|g| g.0 == gain).map_or(8, |g| g.1);
        self.mask(bus, 0x0c, if_gain, 0x9f)?;
        let (mut lna, mut mixer, mut total) = (0, 0, 0);
        while total < gain && lna < 15 {
            lna += 1;
            total += LNA_STEPS[lna];
            if total >= gain {
                break;
            }
            mixer += 1;
            total += MIXER_STEPS[mixer];
        }
        self.mask(bus, 0x05, lna as u8, 0x0f)?;
        self.mask(bus, 0x07, mixer as u8, 0x0f)?;
        Ok(f64::from(gain) / 10.0)
    }

    /// Switches the tuner off.
    pub fn standby(&mut self, bus: &dyn I2c) -> Result<(), RtlError> {
        for (reg, value) in [
            (0x06, 0xb1),
            (0x05, 0xa0),
            (0x07, 0x3a),
            (0x08, 0x40),
            (0x09, 0xc0),
            (0x0a, 0x36),
            (0x0c, 0x35),
            (0x0f, 0x68),
            (0x11, 0x03),
            (0x17, 0xf4),
            (0x19, 0x0c),
        ] {
            self.set(bus, reg, value)?;
        }
        Ok(())
    }
}

/// The gain there is nearest to `db`, in tenths of a dB.
pub(crate) fn nearest_gain(db: f64) -> i32 {
    let off = |g: i32| (f64::from(g) - db * 10.0).abs();
    LOW_GAINS
        .into_iter()
        .map(|g| g.0)
        .chain(GAINS_DB10)
        .min_by(|&a, &b| off(a).total_cmp(&off(b)))
        .unwrap_or(0)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// A tuner that remembers its registers, and whose PLL locks in its range.
    pub(crate) struct Chip {
        pub addr: u8,
        pub xtal: u32,
        pub regs: RefCell<[u8; 32]>,
        pub gpio: Cell<u8>,
        pub locks: bool,
    }

    impl Chip {
        pub fn new(addr: u8, xtal: u32) -> Self {
            Self {
                addr,
                xtal,
                regs: RefCell::new([0; 32]),
                gpio: Cell::new(0),
                locks: true,
            }
        }

        /// The local oscillator the registers give, Hz.
        pub fn lo_hz(&self) -> f64 {
            let r = self.regs.borrow();
            let nint = 13 + 4 * u32::from(r[0x14] & 0x3f) + u32::from(r[0x14] >> 6);
            let sdm = f64::from(u16::from_be_bytes([r[0x16], r[0x15]])) / 65536.0;
            let div = f64::from(2u32 << (r[0x10] >> 5));
            2.0 * f64::from(self.xtal) * (f64::from(nint) + sdm) / div
        }
    }

    impl I2c for Chip {
        fn i2c_write(&self, addr: u8, data: &[u8]) -> Result<(), RtlError> {
            if addr != self.addr {
                return Err(RtlError::Usb("no answer".into()));
            }
            assert!(data.len() <= 8, "message too long");
            let at = usize::from(data[0]);
            self.regs.borrow_mut()[at..at + data.len() - 1].copy_from_slice(&data[1..]);
            Ok(())
        }
        fn i2c_read(&self, addr: u8, len: usize) -> Result<Vec<u8>, RtlError> {
            if addr != self.addr {
                return Err(RtlError::Usb("no answer".into()));
            }
            // VCO fine tune as the model expects it (the divider is used as it is), and a
            // filter calibration code
            let fine = if addr == R820T_ADDR { 0x20 } else { 0x10 };
            let status = [0x96u8, 0, if self.locks { 0x40 } else { 0 }, 0, fine | 7];
            Ok(status[..len].iter().map(|v| v.reverse_bits()).collect())
        }
        fn set_gpio(&self, pin: u8, on: bool) -> Result<(), RtlError> {
            let bit = 1 << pin;
            self.gpio
                .set(self.gpio.get() & !bit | if on { bit } else { 0 });
            Ok(())
        }
    }

    fn chip(model: Model) -> Chip {
        Chip::new(model.address(), model.xtal())
    }

    #[test]
    fn tunes_within_one_step() {
        for model in [Model::R820T, Model::R828D, Model::BlogV4] {
            let c = chip(model);
            let mut t = R82xx::new(&c, model).expect("init");
            let if_hz = t.set_bandwidth(&c, WIDEST_HZ).expect("bandwidth");
            assert_eq!(if_hz, 1_815_000);
            for mhz in [
                29.5, 50.7, 145.0, 435.25, 437.0, 915.0, 1255.0, 1265.0, 1760.0,
            ] {
                let hz = (mhz * 1e6) as u64;
                t.set_freq(&c, hz).expect("tune");
                let off = c.lo_hz() - f64::from(if_hz) - hz as f64;
                assert!(off.abs() < 250.0, "{model:?} {mhz} MHz: {off} Hz off");
            }
        }
    }

    #[test]
    fn frequencies_out_of_range() {
        let c = chip(Model::R820T);
        let mut t = R82xx::new(&c, Model::R820T).expect("init");
        for hz in [20_000_000, 1_800_000_000, 2_400_000_000] {
            assert!(t.set_freq(&c, hz).is_err(), "{hz}");
        }
        let mut c = c;
        c.locks = false;
        let e = t.set_freq(&c, 1_265_000_000).expect_err("no lock");
        assert!(e.to_string().contains("did not lock"), "{e}");
    }

    #[test]
    fn filter_widths() {
        let c = chip(Model::R820T);
        let mut t = R82xx::new(&c, Model::R820T).expect("init");
        // as librtlsdr computes them: the filter's setting and the middle of its passband
        for (hz, reg, if_hz) in [
            (2_400_000, 0x8f, 1_815_000),
            (2_000_000, 0xaf, 1_625_000),
            (1_700_000, 0xef, 1_450_000),
            (1_000_000, 0xeb, 1_700_000),
            (300_000, 0xe6, 2_125_000),
        ] {
            assert_eq!(t.set_bandwidth(&c, hz).expect("set"), if_hz, "{hz}");
            assert_eq!(c.regs.borrow()[0x0b] & 0xef, reg, "{hz}");
        }
    }

    #[test]
    fn gains() {
        let c = chip(Model::R820T);
        let mut t = R82xx::new(&c, Model::R820T).expect("init");
        let mut set = |g| {
            let got = t.set_gain(&c, g).expect("gain");
            let r = c.regs.borrow();
            (got, r[0x05] & 0x1f, r[0x07] & 0x1f, r[0x0c] & 0x9f)
        };
        assert_eq!(set(0.0), (0.0, 0x10, 0, 8));
        assert_eq!(set(30.0), (29.7, 0x10 | 8, 8, 8));
        assert_eq!(set(99.0), (49.6, 0x10 | 15, 14, 8));
        assert_eq!(set(-9.0), (-8.6, 0x10, 0, 4));
        assert_eq!(set(-50.0), (-21.0, 0x10, 0, 0));
    }

    #[test]
    fn inputs_of_the_blog_v4() {
        let c = chip(Model::BlogV4);
        let mut t = R82xx::new(&c, Model::BlogV4).expect("init");
        t.set_freq(&c, 145_000_000).expect("VHF");
        assert_eq!(c.regs.borrow()[0x05] & 0x60, 0x60);
        assert_eq!(c.gpio.get(), 1 << 5);
        t.set_freq(&c, 1_265_000_000).expect("UHF");
        assert_eq!(c.regs.borrow()[0x05] & 0x60, 0x00);
        assert_eq!(c.regs.borrow()[0x17] & 0x08, 0x08);
    }
}
