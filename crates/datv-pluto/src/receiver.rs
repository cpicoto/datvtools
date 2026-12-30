// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! The Pluto DVB-T / DVB-T2 receiver: the receive chain of [`datv_hackrf`] with a Pluto, or a
//! recording made with one, as its input.
//!
//! All samples cross the network, 4 bytes each, so the radio runs no faster than the channel
//! needs: at the first multiple of its native rate from [`LEAST_RATE_HZ`] up, 4.57 Msps
//! (146 Mbit/s) for 2 MHz and 9.14 Msps (293 Mbit/s) for 8 MHz. To look for a signal of any width
//! it runs at [`SCAN_RATE_HZ`]; a network too slow for that only loses samples between two spectra.
//!
//! Analogue television needs more: 13.71 Msps for FM up to [`FM_WIDTH_MHZ`] wide and 20 Msps for
//! wider, which few networks carry without losses, and 9.14 Msps for AM.
//!
//! The transceiver takes its own DC offset out, and what is left is taken out before the channel
//! is decoded, so the radio is tuned to the middle of the channel.

use std::path::PathBuf;
use std::time::Instant;

use datv_dvbt::params::{narrow_channel, native_rate_hz};
use datv_hackrf::atv::{AtvMode, AM_WIDTH_MHZ};
use datv_hackrf::detect::occupied_hz;
use datv_hackrf::{
    bandwidth_ok, would_overwrite, AtvFields, AtvOptions, Capture, FileInput, HackRfDvbt,
    HackRfError, HackRfSettings, HackRfStatus, Input, IqFormat, Samples, Standard, Status, TsSink,
};
use serde::Serialize;

use crate::device::{Pluto, Running, Tune};
use crate::iiod::PlutoError;

/// Without its FIR filter the transceiver starts at 2.08 Msps; this leaves its filters room
/// around a narrow channel.
pub const LEAST_RATE_HZ: f64 = 4.55e6;
/// Holds an 8 MHz channel and noise on both sides.
pub const SCAN_RATE_HZ: u32 = 13_714_286;
/// More than the network of a Pluto+ carries for long.
const MOST_RATE_HZ: f64 = 20e6;
/// The part of an FM-ATV signal taken in when nothing else is asked for (MHz): what
/// [`SCAN_RATE_HZ`] holds.
pub const FM_WIDTH_MHZ: f64 = 12.0;
/// The radio is tuned this far above the carrier of an AM picture, to the middle of the signal.
pub const AM_OFFSET_KHZ: f64 = 2900.0;
const AM_RATE_HZ: u32 = 9_142_857;
/// The rate for 1.7 MHz, which is resampled from any.
const RATE_1_7_HZ: u32 = 4_600_000;
/// What the transceiver reaches with every firmware that opens its range, MHz. Without that it is
/// 325 to 3800; the radio refuses the rest.
pub const FREQUENCY_MHZ: std::ops::RangeInclusive<f64> = 70.0..=6000.0;
pub const GAIN_DB: std::ops::RangeInclusive<f64> = -10.0..=77.0;
/// The part of the sampled band the analog filter lets through.
const FILTER_SHARE: f64 = 0.8;
/// The Pluto+ with its own name on the network.
pub const DEFAULT_HOST: &str = "plutoplus.local";
/// The radio's name in the log messages.
const TAG: &str = "Pluto";

/// Receiver settings.
#[derive(Debug, Clone, PartialEq)]
pub struct PlutoSettings {
    /// Channel centre (MHz).
    pub frequency_mhz: f64,
    /// Channel bandwidth (MHz): 1 to 8, or a narrow channel: 0.0625, 0.125, 0.25, 0.333, 0.5 or
    /// 0.667. When the bandwidth is to be found it only says how a recording was made.
    pub bandwidth_mhz: f64,
    pub standard: Standard,
    /// Analogue television (see [`HackRfSettings::atv`]).
    pub atv: Option<AtvOptions>,
    /// Gain, dB; `None`: the radio's own control.
    pub gain_db: Option<f64>,
    /// The receiver used, 1 or 2.
    pub input: u8,
    /// The radio is tuned this far above the channel (kHz).
    pub tuning_offset_khz: f64,
    /// Radio clock error to correct (ppm, positive = the radio runs fast).
    pub ppm: f64,
    /// Host name or address, with `:port` if it is not 30431.
    pub host: String,
}

impl Default for PlutoSettings {
    fn default() -> Self {
        Self {
            frequency_mhz: 435.25,
            bandwidth_mhz: 2.0,
            standard: Standard::Auto,
            atv: None,
            gain_db: None,
            input: 1,
            tuning_offset_khz: 0.0,
            ppm: 0.0,
            host: DEFAULT_HOST.into(),
        }
    }
}

impl PlutoSettings {
    /// How the radio is set up for a channel of `bandwidth_mhz` on the frequency asked for, or to
    /// look for one (`None`).
    pub fn capture(&self, bandwidth_mhz: Option<f64>) -> Result<Capture, String> {
        let bw = bandwidth_mhz.unwrap_or(8.0);
        if !bandwidth_ok(bw) {
            return Err(format!(
                "no channel is {bw} MHz wide: 1 to 8, or 0.0625, 0.125, 0.25, 0.333, 0.5, 0.667"
            ));
        }
        self.check_frequency()?;
        let offset = self.tuning_offset_khz.abs() * 1e3;
        // from the radio's tuning to the far edge of the channel
        let reach = offset + occupied_hz(bw) / 2.0;
        let rate = match bandwidth_mhz {
            None => f64::from(SCAN_RATE_HZ),
            Some(_) => channel_rate(bw, reach),
        };
        if reach.is_nan() || rate > MOST_RATE_HZ || rate < 2.2 * reach {
            return Err(format!(
                "a tuning offset of {} kHz is too much for a {bw} MHz channel",
                self.tuning_offset_khz
            ));
        }
        Ok(Capture {
            rate_hz: rate.round(),
            center_mhz: self.frequency_mhz + self.tuning_offset_khz / 1e3,
            filter_hz: (FILTER_SHARE * rate).max(2.0 * 1.08 * reach) as u32,
        })
    }

    fn check_frequency(&self) -> Result<(), String> {
        if FREQUENCY_MHZ.contains(&self.frequency_mhz) {
            return Ok(());
        }
        Err(format!(
            "frequency {} MHz is outside the Pluto's range, {} to {} MHz",
            self.frequency_mhz,
            FREQUENCY_MHZ.start(),
            FREQUENCY_MHZ.end()
        ))
    }

    /// How the radio is set up for analogue television on the frequency asked for.
    pub fn capture_atv(&self, mode: AtvMode) -> Result<Capture, String> {
        self.check_frequency()?;
        let offset = self.tuning_offset_khz * 1e3;
        let (need, rates) = match mode {
            AtvMode::Fm => (
                2.0 * offset.abs() + self.bandwidth_mhz * 1e6,
                [f64::from(SCAN_RATE_HZ), MOST_RATE_HZ],
            ),
            // from the cut sideband to the highest sound carrier
            AtvMode::Am => (
                2.0 * (0.75e6 + offset).max(6.9e6 - offset),
                [f64::from(AM_RATE_HZ), f64::from(SCAN_RATE_HZ)],
            ),
        };
        let rate = rates.into_iter().find(|r| need <= 0.9 * r).ok_or_else(|| {
            format!(
                "an {} signal of {} MHz with a tuning offset of {} kHz is too wide for this radio",
                mode.name(),
                self.bandwidth_mhz,
                self.tuning_offset_khz
            )
        })?;
        Ok(Capture {
            rate_hz: rate,
            center_mhz: self.frequency_mhz + self.tuning_offset_khz / 1e3,
            filter_hz: need as u32,
        })
    }

    /// These, for a picture that was found.
    fn for_found(&self, mode: AtvMode) -> Self {
        let (bandwidth_mhz, tuning_offset_khz) = match mode {
            AtvMode::Fm => (FM_WIDTH_MHZ, 0.0),
            AtvMode::Am => (AM_WIDTH_MHZ, AM_OFFSET_KHZ),
        };
        Self {
            bandwidth_mhz,
            tuning_offset_khz,
            ..self.clone()
        }
    }

    /// The kind of analogue television asked for, if one is.
    fn mode(&self) -> Option<AtvMode> {
        self.atv.and_then(|a| a.mode)
    }

    /// How the radio is set up to look for a signal.
    fn scan(&self) -> Result<Capture, String> {
        let offset = Self {
            tuning_offset_khz: self.scan_offset_khz(),
            ..self.clone()
        };
        offset.capture(None)
    }

    /// How a recording was made, or the radio is set up when nothing has to be found.
    fn channel(&self) -> Result<Capture, String> {
        match self.mode() {
            Some(mode) => self.capture_atv(mode),
            None => self.capture(Some(self.bandwidth_mhz)),
        }
    }

    /// Whether these say how a recording was made: to ask before an output is created.
    pub fn check_recording(&self) -> Result<(), PlutoError> {
        self.channel().map(drop).map_err(PlutoError::Settings)
    }

    /// Whether a receiver can start with these: to ask before an output is created. `auto`: the
    /// bandwidth is to be found.
    pub fn check(&self, auto: bool) -> Result<(), PlutoError> {
        let bad = |e| Err(PlutoError::Settings(e));
        if self.gain_db.is_some_and(|g| !GAIN_DB.contains(&g)) {
            let (least, most) = (GAIN_DB.start(), GAIN_DB.end());
            return bad(format!("the gain goes from {least} to {most} dB"));
        }
        if !(1..=2).contains(&self.input) {
            return bad("a Pluto has the receivers 1 and 2".into());
        }
        if let Some((atv, mode)) = self.atv.as_ref().zip(self.mode()) {
            atv.check(mode, self.bandwidth_mhz)
                .map_err(PlutoError::Settings)?;
        }
        if auto {
            return self.scan().map(drop).map_err(PlutoError::Settings);
        }
        if self.mode().is_none() {
            self.chain()
                .effective_standard()
                .map_err(PlutoError::Settings)?;
        }
        self.check_recording()
    }

    /// `tuning_offset_khz` is that of the digital channels, unless only a picture is wanted.
    fn scan_offset_khz(&self) -> f64 {
        if self.mode().is_some() {
            0.0
        } else {
            self.tuning_offset_khz
        }
    }

    fn tune(&self, c: &Capture) -> Tune {
        Tune {
            freq_hz: (c.center_mhz * 1e6 * (1.0 - self.ppm * 1e-6)).round() as u64,
            rate_hz: c.rate_hz as u32,
            filter_hz: c.filter_hz,
            gain_db: self.gain_db,
        }
    }

    /// For the receive chain, which takes from these what it needs.
    fn chain(&self) -> HackRfSettings {
        HackRfSettings {
            frequency_mhz: self.frequency_mhz,
            bandwidth_mhz: self.bandwidth_mhz,
            standard: self.standard,
            atv: self.atv,
            ..HackRfSettings::default()
        }
    }
}

/// The least rate that holds `reach` Hz on both sides of the tuning.
fn channel_rate(bw: f64, reach: f64) -> f64 {
    if (bw - 1.7).abs() < 1e-9 {
        return f64::from(RATE_1_7_HZ).max(2.2 * reach);
    }
    let native = native_rate_hz(bw);
    let first = (LEAST_RATE_HZ / native).ceil().max(1.0);
    // a narrow channel's filters are only cheap at multiples of the first
    let step = if narrow_channel(bw).is_some() {
        first
    } else {
        1.0
    };
    let mut d = first;
    while native * d < 2.2 * reach && native * d <= MOST_RATE_HZ {
        d += step;
    }
    native * d
}

/// Where the samples come from.
#[derive(Debug, Clone)]
pub enum Source {
    /// The Pluto at `host`.
    Radio,
    /// An IQ recording at the rate the settings give, tuned as they say. `realtime` plays it at
    /// the radio's pace.
    File {
        path: PathBuf,
        format: IqFormat,
        realtime: bool,
    },
}

/// Fields only this hardware has, under `hardware` in the status (docs/STATUS.md).
#[derive(Debug, Clone, Default, Serialize)]
pub struct Hardware {
    /// Empty for a recording.
    pub model: String,
    pub firmware: String,
    /// The receiver used, 1 or 2.
    pub input: u8,
    /// The gain now, dB; `null` for a recording.
    pub gain_db: Option<f64>,
    /// The radio sets the gain itself.
    pub gain_auto: bool,
    /// Samples a second.
    pub radio_rate: f64,
    /// Width of the radio's filter, Hz.
    pub filter_hz: u32,
    /// Input level (dBFS, 0 = full scale sine).
    pub input_dbfs: f64,
    /// Fraction of samples at the limits of the converter (overload when above about 0.001).
    pub clip_fraction: f64,
    /// Buffers lost because the network or the PC fell behind, as far as they can be counted: an
    /// overflow of the radio counts as one, however long it was. Not counted while scanning.
    pub dropped_transfers: u64,
    pub cfo_hz: f64,
    pub clock_ppm: f64,
    pub reacquisitions: u64,
    /// Of an analogue signal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub atv: Option<AtvFields>,
}

/// A status line (docs/STATUS.md).
pub type PlutoStatus = Status<Hardware>;

fn status(s: HackRfStatus, t_s: f64, hardware: &Hardware) -> PlutoStatus {
    let hardware = Hardware {
        radio_rate: s.radio_rate,
        filter_hz: s.filter_hz,
        input_dbfs: s.input_dbfs,
        clip_fraction: s.clip_fraction,
        dropped_transfers: s.dropped_transfers,
        cfo_hz: s.cfo_hz,
        clock_ppm: s.clock_ppm,
        reacquisitions: s.reacquisitions,
        atv: s.hardware.map(|h| h.atv),
        ..hardware.clone()
    };
    Status::new(s, t_s, hardware)
}

/// A Pluto as the input of the receive chain.
struct RadioInput {
    settings: PlutoSettings,
    name: String,
    radio: Running,
    capture: Capture,
}

impl RadioInput {
    fn open(settings: &PlutoSettings, scan: bool) -> Result<Self, PlutoError> {
        let capture = if scan {
            settings.scan()
        } else {
            settings.channel()
        }
        .map_err(PlutoError::Settings)?;
        let radio = Pluto::open(&settings.host, settings.input)?;
        let name = format!("{} at {}", radio.info().name, settings.host);
        tracing::info!("[{TAG}] {name}, firmware {}", radio.info().firmware);
        let tune = settings.tune(&capture);
        log(&tune);
        let radio = Running::start(radio, &tune, scan)?;
        Ok(Self {
            settings: settings.clone(),
            name,
            radio,
            capture,
        })
    }
}

impl RadioInput {
    fn retune(
        &mut self,
        capture: Result<Capture, String>,
        scan: bool,
    ) -> Result<Result<(), String>, String> {
        let capture = match capture {
            Ok(c) => c,
            Err(e) => return Ok(Err(e)),
        };
        let tune = self.settings.tune(&capture);
        log(&tune);
        self.radio.retune(&tune, scan).map_err(|e| e.to_string())?;
        self.capture = capture;
        Ok(Ok(()))
    }
}

fn log(t: &Tune) {
    tracing::info!(
        "[{TAG}] {:.4} MHz, {:.4} Msps, filter {:.2} MHz, gain {}",
        t.freq_hz as f64 / 1e6,
        f64::from(t.rate_hz) / 1e6,
        f64::from(t.filter_hz) / 1e6,
        t.gain_db
            .map_or("automatic".into(), |g| format!("{g:.0} dB"))
    );
}

/// Signed 12-bit samples in 16 bits as the 32-bit floats of the receive chain.
fn floats(iq: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 * iq.len());
    for b in iq.chunks_exact(2) {
        let v = f32::from(i16::from_le_bytes([b[0], b[1]])) / 2048.0;
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

impl Input for RadioInput {
    fn name(&self) -> String {
        self.name.clone()
    }

    fn is_f32(&self) -> bool {
        true
    }

    fn capture(&self) -> Capture {
        self.capture
    }

    fn next(&mut self) -> Result<Samples, String> {
        let next = self.radio.samples()?;
        Ok(next.map_or(Samples::Wait, |b| Samples::Data(floats(&b))))
    }

    fn set_up(
        &mut self,
        _base: &HackRfSettings,
        bandwidth_mhz: Option<f64>,
    ) -> Result<Result<(), String>, String> {
        let capture = match bandwidth_mhz {
            None => self.settings.scan(),
            bw => self.settings.capture(bw),
        };
        self.retune(capture, bandwidth_mhz.is_none())
    }

    fn set_up_atv(
        &mut self,
        _base: &HackRfSettings,
        mode: AtvMode,
    ) -> Result<Result<(), String>, String> {
        let capture = self.settings.for_found(mode).capture_atv(mode);
        self.retune(capture, false)
    }

    fn dropped(&self) -> u64 {
        self.radio.lost()
    }
}

type Gain = Box<dyn Fn() -> Option<f64> + Send + Sync>;

/// A running receiver. Dropping it stops everything.
pub struct PlutoReceiver {
    chain: HackRfDvbt,
    hardware: Hardware,
    gain: Gain,
    started: Instant,
}

impl PlutoReceiver {
    /// Receives one channel. `record` writes the samples too, as signed 8-bit I/Q.
    pub fn start(
        settings: &PlutoSettings,
        source: Source,
        record: Option<PathBuf>,
        ts_sink: TsSink,
    ) -> Result<Self, PlutoError> {
        settings.check(false)?;
        if let (Source::File { path, .. }, Some(rec)) = (&source, &record) {
            if would_overwrite(path, rec) {
                return Err(PlutoError::Settings(format!(
                    "{} is the recording being read",
                    rec.display()
                )));
            }
        }
        let (input, hardware, gain) = open(settings, source, false)?;
        let chain = HackRfDvbt::start_input(settings.chain(), input, TAG, record, ts_sink);
        Self::running(chain, hardware, gain)
    }

    /// Finds the bandwidth and standard of the signal on the frequency asked for, decodes it,
    /// and looks again when it goes away (see [`datv_hackrf::auto`]).
    pub fn start_auto(
        settings: &PlutoSettings,
        source: Source,
        ts_sink: TsSink,
    ) -> Result<Self, PlutoError> {
        settings.check(true)?;
        let (input, hardware, gain) = open(settings, source, true)?;
        let chain = HackRfDvbt::start_auto_input(settings.chain(), input, TAG, ts_sink);
        Self::running(chain, hardware, gain)
    }

    fn running(
        chain: Result<HackRfDvbt, HackRfError>,
        hardware: Hardware,
        gain: Gain,
    ) -> Result<Self, PlutoError> {
        Ok(Self {
            chain: chain.map_err(settings_error)?,
            hardware,
            gain,
            started: Instant::now(),
        })
    }

    /// Latest status (updated about 4 times a second).
    pub fn status(&self) -> PlutoStatus {
        let t = self.started.elapsed().as_secs_f64();
        let mut s = status(self.chain.status(), t, &self.hardware);
        s.hardware.gain_db = (self.gain)();
        s
    }

    /// The source is gone or the file finished.
    pub fn finished(&self) -> bool {
        self.chain.finished()
    }

    /// Stops the radio, and says whether the run was complete: the error is the first failure
    /// that cost input or output.
    pub fn finish(self) -> Result<(), String> {
        self.chain.finish()
    }
}

fn settings_error(e: HackRfError) -> PlutoError {
    PlutoError::Settings(match e {
        HackRfError::Usb(e) => e,
        e => e.to_string(),
    })
}

/// The input, what it is, and what reads its gain.
type Opened = (Box<dyn Input>, Hardware, Gain);

/// `scan`: the signal is to be found.
fn open(settings: &PlutoSettings, source: Source, scan: bool) -> Result<Opened, PlutoError> {
    match source {
        Source::Radio => {
            let input = RadioInput::open(settings, scan)?;
            let hardware = Hardware {
                model: input.radio.info().name.clone(),
                firmware: input.radio.info().firmware.clone(),
                input: settings.input,
                gain_auto: settings.gain_db.is_none(),
                ..Hardware::default()
            };
            let gain = Box::new(input.radio.gain());
            Ok((Box::new(input), hardware, gain))
        }
        Source::File {
            path,
            format,
            realtime,
        } => {
            // a recording has the rate of the bandwidth it was made with
            let capture = settings.channel().map_err(PlutoError::Settings)?;
            let input = FileInput::with_capture(capture, path, format, realtime, false)
                .map_err(settings_error)?;
            Ok((Box::new(input), Hardware::default(), Box::new(|| None)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(bandwidth_mhz: f64, tuning_offset_khz: f64) -> PlutoSettings {
        PlutoSettings {
            bandwidth_mhz,
            tuning_offset_khz,
            ..PlutoSettings::default()
        }
    }

    #[test]
    fn rates() {
        for (bw, rate) in [
            (0.0625, 4_571_429.0),
            (0.125, 4_571_429.0),
            (0.25, 4_571_429.0),
            (0.333, 4_571_429.0),
            (0.5, 4_571_429.0),
            (0.667, 4_571_429.0),
            (1.0, 4_571_429.0),
            (1.5, 5_142_857.0),
            (1.7, 4_600_000.0),
            (2.0, 4_571_429.0),
            (3.0, 6_857_143.0),
            (4.0, 4_571_429.0),
            (6.0, 6_857_143.0),
            (8.0, 9_142_857.0),
        ] {
            let c = at(bw, 0.0).capture(Some(bw)).expect("fits");
            assert_eq!((c.rate_hz, c.center_mhz), (rate, 435.25), "{bw}");
            let filter = f64::from(c.filter_hz);
            assert!(
                filter > occupied_hz(bw) && filter < 0.95 * rate,
                "{bw}: {filter}"
            );
        }
        let scan = at(2.0, 0.0).capture(None).expect("fits");
        assert_eq!(scan.rate_hz, 13_714_286.0);
    }

    #[test]
    fn a_tuning_offset_raises_the_rate() {
        for bw in [0.333, 1.7, 2.0, 6.0] {
            let c = at(bw, 1750.0).capture(Some(bw)).expect("fits");
            let edge = 1.75e6 + occupied_hz(bw) / 2.0;
            assert!(c.rate_hz / 2.0 > 1.09 * edge, "{bw}: {c:?}");
            assert!((c.center_mhz - 437.0).abs() < 1e-9);
        }
        assert!(at(2.0, 9000.0).capture(Some(2.0)).is_err());
        assert!(at(2.0, f64::NAN).capture(Some(2.0)).is_err());
        assert!(at(2.0, -3000.0).capture(None).is_err());
    }

    #[test]
    fn checks_what_a_start_refuses() {
        assert!(at(8.0, 0.0).check(false).is_ok());
        for bw in [0.032, 9.0, f64::NAN] {
            assert!(at(bw, 0.0).check(false).is_err(), "{bw}");
            assert!(at(bw, 0.0).check(true).is_ok(), "{bw}");
        }
        for s in [
            PlutoSettings {
                frequency_mhz: 28.0,
                ..at(2.0, 0.0)
            },
            PlutoSettings {
                gain_db: Some(90.0),
                ..at(2.0, 0.0)
            },
            PlutoSettings {
                input: 3,
                ..at(2.0, 0.0)
            },
            PlutoSettings {
                standard: Standard::DvbT,
                ..at(1.7, 0.0)
            },
        ] {
            assert!(s.check(false).is_err(), "{s:?}");
        }
    }

    #[test]
    fn full_scale_is_one() {
        let iq = [2047i16, -2048, 0, 1024].map(i16::to_le_bytes).concat();
        let x: Vec<f32> = floats(&iq)
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        assert_eq!(x, [2047.0 / 2048.0, -1.0, 0.0, 0.5]);
    }
}
