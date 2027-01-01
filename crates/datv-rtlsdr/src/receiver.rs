// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! The RTL-SDR DVB-T / DVB-T2 receiver: the receive chain of [`datv_hackrf`] with an RTL-SDR, or
//! a recording made with one, as its input.
//!
//! The radio always runs at [`SAMPLE_RATE`]: the fastest that these sticks sustain without
//! losing samples, and a whole fraction of their clock. That holds every channel up to
//! [`MAX_BANDWIDTH_MHZ`]; wider ones are refused. The front end resamples to the channel's own
//! rate.
//!
//! Of analogue television on AM that is the coarse part of the picture ([`AM_OFFSET_KHZ`]); FM does
//! not fit at all.
//!
//! The supported tuners leave no DC spike, so the radio is tuned to the middle of the channel. The
//! converter's own offset, about half a step, is taken out before the channel is decoded.

use std::path::PathBuf;
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, TrySendError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use datv_dvbt::params::very_narrow_channel;
use datv_hackrf::atv::AtvMode;
use datv_hackrf::detect::occupied_hz;
use datv_hackrf::{
    bandwidth_ok, AtvFields, AtvOptions, Capture, FileInput, HackRfDvbt, HackRfError,
    HackRfSettings, HackRfStatus, Input, IqFormat, Samples, Standard, Status, TsSink,
};
use serde::Serialize;

use crate::agc::{Agc, START_DB};
use crate::device::{RtlError, RtlSdr, RxStream, Tune};

/// Samples a second, always.
pub const SAMPLE_RATE: u32 = 2_400_000;
/// The widest channel the sampled band holds.
pub const MAX_BANDWIDTH_MHZ: f64 = 2.0;
/// What the supported tuners reach, MHz.
pub const FREQUENCY_MHZ: std::ops::RangeInclusive<f64> = 28.8..=1766.0;
/// A channel must end this far from the middle of the sampled band: beyond, the filters of the
/// stick weaken it.
const BAND_EDGE_HZ: f64 = 1.15e6;
/// The radio is tuned this far above the carrier of an AM picture: the band then holds 0.35 MHz of
/// one sideband and 1.95 MHz of the other, a third of the detail of a whole picture, without its
/// colour and sound.
pub const AM_OFFSET_KHZ: f64 = 800.0;
/// USB transfers of 128 KiB that wait for the DSP thread at most: 7 s.
const QUEUED_TRANSFERS: usize = 256;
/// The radio's name in the log messages.
const TAG: &str = "RTL-SDR";
const RADIO_LOST: &str = "the RTL-SDR stopped sending samples (unplugged?)";

/// Receiver settings.
#[derive(Debug, Clone, PartialEq)]
pub struct RtlSettings {
    /// Channel centre (MHz).
    pub frequency_mhz: f64,
    /// Channel bandwidth (MHz): 1 to 2, or a narrow channel: 0.0125, 0.025, 0.03125, 0.05,
    /// 0.0625, 0.125, 0.25, 0.333, 0.5 or 0.667. Not used when the bandwidth is to be found.
    pub bandwidth_mhz: f64,
    pub standard: Standard,
    /// Analogue television (see [`HackRfSettings::atv`]); on AM only.
    pub atv: Option<AtvOptions>,
    /// Tuner gain, dB; `None`: automatic ([`crate::agc`]).
    pub gain_db: Option<f64>,
    /// Antenna power (bias tee) on boards that have it.
    pub bias_tee: bool,
    /// The radio is tuned this far above the channel (kHz).
    pub tuning_offset_khz: f64,
    /// Radio clock error to correct (ppm, positive = the radio runs fast).
    pub ppm: f64,
    /// Serial number (or its end) of the RTL-SDR to use; empty = the first one.
    pub serial: String,
}

impl Default for RtlSettings {
    fn default() -> Self {
        Self {
            frequency_mhz: 435.25,
            bandwidth_mhz: 2.0,
            standard: Standard::Auto,
            atv: None,
            gain_db: None,
            bias_tee: false,
            tuning_offset_khz: 0.0,
            ppm: 0.0,
            serial: String::new(),
        }
    }
}

impl RtlSettings {
    /// How the radio is set up for a channel of `bandwidth_mhz` on the frequency asked for.
    pub fn capture(&self, bandwidth_mhz: f64) -> Result<Capture, String> {
        if bandwidth_mhz > MAX_BANDWIDTH_MHZ {
            return Err(format!(
                "a {bandwidth_mhz} MHz channel is too wide for an RTL-SDR, which receives up to \
                 {MAX_BANDWIDTH_MHZ} MHz; a HackRF receives it"
            ));
        }
        if !bandwidth_ok(bandwidth_mhz) && very_narrow_channel(bandwidth_mhz).is_none() {
            return Err(format!("no channel is {bandwidth_mhz} MHz wide"));
        }
        let room = BAND_EDGE_HZ - occupied_hz(bandwidth_mhz) / 2.0;
        if self.tuning_offset_khz.abs() * 1e3 > room {
            return Err(format!(
                "a tuning offset of {} kHz leaves part of a {bandwidth_mhz} MHz channel outside \
                 what an RTL-SDR samples; up to {:.0} kHz fits",
                self.tuning_offset_khz,
                (room / 1e3).floor()
            ));
        }
        self.tuned(self.tuning_offset_khz)
    }

    fn tuned(&self, offset_khz: f64) -> Result<Capture, String> {
        if !FREQUENCY_MHZ.contains(&self.frequency_mhz) {
            return Err(format!(
                "frequency {} MHz is outside the RTL-SDR's range, {} to {} MHz",
                self.frequency_mhz,
                FREQUENCY_MHZ.start(),
                FREQUENCY_MHZ.end()
            ));
        }
        Ok(Capture {
            rate_hz: f64::from(SAMPLE_RATE),
            center_mhz: self.frequency_mhz + offset_khz / 1e3,
            filter_hz: SAMPLE_RATE,
        })
    }

    /// How the radio is set up for analogue television, tuned `offset_khz` above the carrier.
    pub fn capture_atv(&self, mode: AtvMode, offset_khz: f64) -> Result<Capture, String> {
        if mode == AtvMode::Fm {
            return Err(
                "FM-ATV is several MHz wide, and an RTL-SDR takes in 2.4 MHz: a HackRF or a \
                 Pluto+ receives it"
                    .into(),
            );
        }
        if offset_khz.is_nan() || offset_khz.abs() > AM_OFFSET_KHZ {
            return Err(format!(
                "a tuning offset of {offset_khz} kHz puts the picture carrier outside what an \
                 RTL-SDR samples; up to {AM_OFFSET_KHZ} kHz fits"
            ));
        }
        self.tuned(offset_khz)
    }

    /// The kind of analogue television asked for, if one is.
    fn mode(&self) -> Option<AtvMode> {
        self.atv.and_then(|a| a.mode)
    }

    /// How a recording was made, or the radio is set up at the start. `auto`: the signal is to be
    /// found.
    fn first(&self, auto: bool) -> Result<Capture, String> {
        match self.mode() {
            Some(mode) => self.capture_atv(mode, self.tuning_offset_khz),
            None if auto => self.capture(MAX_BANDWIDTH_MHZ),
            None => self.capture(self.bandwidth_mhz),
        }
    }

    /// Whether a receiver can start with these: to ask before an output is created. `auto`: the
    /// bandwidth is to be found.
    pub fn check(&self, auto: bool) -> Result<(), RtlError> {
        self.first(auto).map_err(RtlError::Settings)?;
        if let Some((atv, mode)) = self.atv.as_ref().zip(self.mode()) {
            atv.check(mode, self.bandwidth_mhz)
                .map_err(RtlError::Settings)?;
        } else if !auto {
            self.chain()
                .effective_standard()
                .map_err(RtlError::Settings)?;
        }
        Ok(())
    }

    fn tune(&self, c: &Capture) -> Tune {
        Tune {
            freq_hz: (c.center_mhz * 1e6 * (1.0 - self.ppm * 1e-6)).round() as u64,
            rate_hz: SAMPLE_RATE,
            gain_db: self.gain_db.unwrap_or(START_DB),
            bias_tee: self.bias_tee,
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

/// Where the samples come from.
#[derive(Debug, Clone)]
pub enum Source {
    /// An RTL-SDR.
    Radio,
    /// An IQ recording at [`SAMPLE_RATE`], tuned as the settings say. `realtime` plays it at the
    /// radio's pace.
    File {
        path: PathBuf,
        format: IqFormat,
        realtime: bool,
    },
}

/// Fields only this hardware has, under `hardware` in the status (docs/STATUS.md).
#[derive(Debug, Clone, Default, Serialize)]
pub struct Hardware {
    /// The tuner chip; empty for a recording.
    pub tuner: String,
    /// The tuner gain now, dB; `null` for a recording.
    pub gain_db: Option<f64>,
    /// The gain follows the input level.
    pub gain_auto: bool,
    pub bias_tee: bool,
    /// Samples a second.
    pub radio_rate: f64,
    /// Input level (dBFS of the 8-bit samples, 0 = full scale sine).
    pub input_dbfs: f64,
    /// Fraction of samples at the limits of the converter (overload when above about 0.001).
    pub clip_fraction: f64,
    /// USB transfers dropped because the PC fell behind.
    pub dropped_transfers: u64,
    pub transfer_errors: u64,
    pub cfo_hz: f64,
    pub clock_ppm: f64,
    pub reacquisitions: u64,
    /// Of an analogue signal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub atv: Option<AtvFields>,
}

/// A status line (docs/STATUS.md).
pub type RtlStatus = Status<Hardware>;

fn status(s: HackRfStatus, t_s: f64, hardware: &Hardware) -> RtlStatus {
    let hardware = Hardware {
        radio_rate: s.radio_rate,
        input_dbfs: s.input_dbfs,
        clip_fraction: s.clip_fraction,
        dropped_transfers: s.dropped_transfers,
        transfer_errors: s.transfer_errors,
        cfo_hz: s.cfo_hz,
        clock_ppm: s.clock_ppm,
        reacquisitions: s.reacquisitions,
        atv: s.hardware.map(|h| h.atv),
        ..hardware.clone()
    };
    Status::new(s, t_s, hardware)
}

/// An RTL-SDR as the input of the receive chain.
struct RadioInput {
    settings: RtlSettings,
    name: String,
    stream: RxStream,
    rx: Receiver<Tagged>,
    capture: Capture,
    dropped: Arc<AtomicU64>,
    /// How often the gain was changed.
    changes: Arc<AtomicU32>,
    agc: Option<Agc>,
    /// Tenths of a dB.
    gain: Arc<AtomicI32>,
}

/// The samples of a transfer, and how often the gain had been changed when they arrived.
type Tagged = (u32, Vec<u8>);

/// The stream, its samples, and the gain set.
type Started = (RxStream, Receiver<Tagged>, f64);

impl RadioInput {
    fn open(
        settings: &RtlSettings,
        capture: Capture,
    ) -> Result<(Self, Hardware, Arc<AtomicI32>), RtlError> {
        let dev = RtlSdr::open(Some(&settings.serial))?;
        let name = format!("{} {}", dev.product(), dev.serial());
        let tuner = dev.tuner().to_owned();
        tracing::info!("[{TAG}] {name}, tuner {tuner}");
        let dropped = Arc::new(AtomicU64::new(0));
        let changes = Arc::new(AtomicU32::new(0));
        let (stream, rx, gain_db) = Self::start(dev, &settings.tune(&capture), &dropped, &changes)?;
        let input = Self {
            settings: settings.clone(),
            name,
            stream,
            rx,
            capture,
            dropped,
            changes,
            agc: settings.gain_db.is_none().then(|| Agc::new(gain_db)),
            gain: Arc::new(AtomicI32::new(tenths(gain_db))),
        };
        let gain = input.gain.clone();
        let hardware = Hardware {
            tuner,
            gain_auto: settings.gain_db.is_none(),
            bias_tee: settings.bias_tee,
            ..Hardware::default()
        };
        Ok((input, hardware, gain))
    }

    fn start(
        mut dev: RtlSdr,
        tune: &Tune,
        dropped: &Arc<AtomicU64>,
        changes: &Arc<AtomicU32>,
    ) -> Result<Started, RtlError> {
        let gain = dev.apply(tune)?;
        tracing::info!(
            "[{TAG}] {:.4} MHz, {:.4} Msps, gain {gain} dB",
            tune.freq_hz as f64 / 1e6,
            f64::from(tune.rate_hz) / 1e6
        );
        let (tx, rx) = sync_channel(QUEUED_TRANSFERS);
        let (dropped, changes) = (dropped.clone(), changes.clone());
        let stream = dev.start_rx(move |b| {
            if let Err(TrySendError::Full(_)) = tx.try_send((changes.load(Ordering::Relaxed), b)) {
                dropped.fetch_add(1, Ordering::Relaxed);
            }
        })?;
        Ok((stream, rx, gain))
    }

    /// The gain to set, if it should change. Samples that waited in the queue since before the
    /// last change say nothing about the gain now.
    fn wanted_gain(&mut self, changes: u32, iq: &[u8]) -> Option<f64> {
        let agc = self.agc.as_mut()?;
        if changes != self.changes.load(Ordering::Relaxed) {
            return None;
        }
        agc.feed(iq)
    }

    /// Tunes the radio without a pause, if it is not there already.
    fn retune(&mut self, c: Capture) -> Result<(), String> {
        if c.center_mhz != self.capture.center_mhz {
            let hz = self.settings.tune(&c).freq_hz;
            self.stream.set_freq(hz).map_err(|e| e.to_string())?;
            tracing::info!("[{TAG}] {:.4} MHz", hz as f64 / 1e6);
            // what still waits was received before
            while self.rx.try_recv().is_ok() {}
        }
        self.capture = c;
        Ok(())
    }

    fn set_gain(&mut self, want: f64) {
        // the error of a radio that is gone shows in the stream
        let Ok(g) = self.stream.set_gain(want) else {
            return;
        };
        tracing::debug!("[{TAG}] gain {g} dB");
        self.changes.fetch_add(1, Ordering::Relaxed);
        if let Some(agc) = self.agc.as_mut() {
            agc.set(g);
        }
        self.gain.store(tenths(g), Ordering::Relaxed);
    }
}

fn tenths(db: f64) -> i32 {
    (db * 10.0).round() as i32
}

impl Input for RadioInput {
    fn name(&self) -> String {
        self.name.clone()
    }

    fn capture(&self) -> Capture {
        self.capture
    }

    fn very_narrow(&self) -> bool {
        true
    }

    fn next(&mut self) -> Result<Samples, String> {
        match self.rx.recv_timeout(Duration::from_millis(250)) {
            Ok((changes, b)) => {
                if let Some(want) = self.wanted_gain(changes, &b) {
                    self.set_gain(want);
                }
                Ok(Samples::Data(b))
            }
            Err(RecvTimeoutError::Timeout) if !self.stream.lost() => Ok(Samples::Wait),
            Err(_) => Err(RADIO_LOST.into()),
        }
    }

    /// The same tuning does for the scan and for every digital channel, so nothing is interrupted.
    fn set_up(
        &mut self,
        _base: &HackRfSettings,
        bandwidth_mhz: Option<f64>,
    ) -> Result<Result<(), String>, String> {
        let capture = match bandwidth_mhz {
            Some(bw) => self.settings.capture(bw),
            None => self.settings.first(true),
        };
        Ok(capture.and_then(|c| self.retune(c)))
    }

    fn set_up_atv(
        &mut self,
        _base: &HackRfSettings,
        mode: AtvMode,
    ) -> Result<Result<(), String>, String> {
        let capture = self.settings.capture_atv(mode, AM_OFFSET_KHZ);
        Ok(capture.and_then(|c| self.retune(c)))
    }

    fn transfer_errors(&self) -> u64 {
        self.stream.transfer_errors()
    }

    fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// A running receiver. Dropping it stops everything.
pub struct RtlReceiver {
    chain: HackRfDvbt,
    hardware: Hardware,
    /// Tenths of a dB; none for a recording.
    gain: Option<Arc<AtomicI32>>,
    started: Instant,
}

impl RtlReceiver {
    /// Receives one channel. `record` writes the raw radio samples (signed 8-bit I/Q) too.
    pub fn start(
        settings: &RtlSettings,
        source: Source,
        record: Option<PathBuf>,
        ts_sink: TsSink,
    ) -> Result<Self, RtlError> {
        let capture = settings.first(false).map_err(RtlError::Settings)?;
        let (input, hardware, gain) = open(settings, source, capture)?;
        let chain = HackRfDvbt::start_input(settings.chain(), input, TAG, record, ts_sink);
        Self::running(chain, hardware, gain)
    }

    /// Finds the bandwidth and standard of the signal on the frequency asked for, decodes it,
    /// and looks again when it goes away (see [`datv_hackrf::auto`]).
    pub fn start_auto(
        settings: &RtlSettings,
        source: Source,
        ts_sink: TsSink,
    ) -> Result<Self, RtlError> {
        let capture = settings.first(true).map_err(RtlError::Settings)?;
        let (input, hardware, gain) = open(settings, source, capture)?;
        let chain = HackRfDvbt::start_auto_input(settings.chain(), input, TAG, ts_sink);
        Self::running(chain, hardware, gain)
    }

    fn running(
        chain: Result<HackRfDvbt, HackRfError>,
        hardware: Hardware,
        gain: Option<Arc<AtomicI32>>,
    ) -> Result<Self, RtlError> {
        Ok(Self {
            chain: chain.map_err(|e| match e {
                HackRfError::Usb(e) => RtlError::Settings(e),
                e => RtlError::Settings(e.to_string()),
            })?,
            hardware,
            gain,
            started: Instant::now(),
        })
    }

    /// Latest status (updated about 4 times a second).
    pub fn status(&self) -> RtlStatus {
        let t = self.started.elapsed().as_secs_f64();
        let mut s = status(self.chain.status(), t, &self.hardware);
        s.hardware.gain_db = self
            .gain
            .as_ref()
            .map(|g| f64::from(g.load(Ordering::Relaxed)) / 10.0);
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

/// The input, what it is, and its gain in tenths of a dB.
type Opened = (Box<dyn Input>, Hardware, Option<Arc<AtomicI32>>);

fn open(settings: &RtlSettings, source: Source, capture: Capture) -> Result<Opened, RtlError> {
    match source {
        Source::Radio => {
            let (input, hardware, gain) = RadioInput::open(settings, capture)?;
            Ok((Box::new(input), hardware, Some(gain)))
        }
        Source::File {
            path,
            format,
            realtime,
        } => {
            let input = FileInput::with_capture(capture, path, format, realtime, false)
                .map_err(|e| RtlError::Settings(e.to_string()))?
                .with_very_narrow();
            Ok((Box::new(input), Hardware::default(), None))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(bandwidth_mhz: f64, tuning_offset_khz: f64) -> RtlSettings {
        RtlSettings {
            bandwidth_mhz,
            tuning_offset_khz,
            ..RtlSettings::default()
        }
    }

    #[test]
    fn channels_that_fit() {
        for bw in [0.0625, 0.125, 0.25, 0.333, 0.5, 0.667, 1.0, 1.5, 1.7, 2.0] {
            let c = at(bw, 0.0).capture(bw).expect("fits");
            assert_eq!((c.rate_hz, c.center_mhz), (2.4e6, 435.25));
        }
        for bw in [2.5, 6.0, 8.0] {
            let e = at(bw, 0.0).capture(bw).expect_err("too wide");
            assert!(e.contains("too wide"), "{e}");
        }
        // the narrower the channel, the farther off the radio may be
        assert!(at(2.0, 190.0).capture(2.0).is_ok());
        assert!(at(2.0, 210.0).capture(2.0).is_err());
        assert!(at(0.333, -900.0).capture(0.333).is_ok());
    }

    #[test]
    fn frequencies_and_clock_error() {
        for mhz in [5.0, 2400.0, f64::NAN] {
            let s = RtlSettings {
                frequency_mhz: mhz,
                ..RtlSettings::default()
            };
            assert!(s.capture(2.0).is_err(), "{mhz}");
        }
        let s = RtlSettings {
            frequency_mhz: 1265.0,
            ppm: 10.0,
            ..at(0.125, 100.0)
        };
        let c = s.capture(0.125).expect("fits");
        assert_eq!(s.tune(&c).freq_hz, 1_265_087_349);
    }

    #[test]
    fn checks_what_a_start_refuses() {
        assert!(at(2.0, 0.0).check(false).is_ok());
        for bw in [0.032, 6.0, f64::NAN] {
            assert!(at(bw, 0.0).check(false).is_err(), "{bw}");
            // not used when it is to be found
            assert!(at(bw, 0.0).check(true).is_ok(), "{bw}");
        }
        assert!(at(0.333, 400.0).check(false).is_ok());
        assert!(at(0.333, 400.0).check(true).is_err());
    }

    fn lost_radio(settings: &RtlSettings, rx: Receiver<Tagged>, agc: Option<Agc>) -> RadioInput {
        RadioInput {
            settings: settings.clone(),
            name: "radio".into(),
            stream: RxStream::lost_for_test(),
            rx,
            capture: settings.capture(2.0).expect("fits"),
            dropped: Arc::default(),
            changes: Arc::default(),
            agc,
            gain: Arc::default(),
        }
    }

    /// However many transfers wait in the queue, those from before a change are not measured.
    #[test]
    fn samples_from_before_a_change_do_not_count() {
        let (_tx, rx) = sync_channel(1);
        let agc = Some(Agc::new(START_DB));
        let mut input = lost_radio(&RtlSettings::default(), rx, agc);
        let overload = vec![0x80; 131_072];
        input.changes.store(1, Ordering::Relaxed);
        for _ in 0..QUEUED_TRANSFERS {
            assert_eq!(input.wanted_gain(0, &overload), None);
        }
        assert!((0..10).any(|_| input.wanted_gain(1, &overload).is_some()));
    }

    /// Losing the radio ends the reception with an error, found bandwidth or not.
    #[test]
    fn a_lost_radio_is_a_failure() {
        for auto in [false, true] {
            let settings = RtlSettings::default();
            let (_tx, rx) = sync_channel(1);
            let input = Box::new(lost_radio(&settings, rx, None));
            let sink: TsSink = Box::new(|_| {});
            let chain = if auto {
                HackRfDvbt::start_auto_input(settings.chain(), input, TAG, sink)
            } else {
                HackRfDvbt::start_input(settings.chain(), input, TAG, None, sink)
            };
            let r = RtlReceiver::running(chain, Hardware::default(), None).expect("start");
            let t0 = Instant::now();
            while !r.finished() {
                assert!(t0.elapsed() < Duration::from_secs(20), "still running");
                std::thread::sleep(Duration::from_millis(10));
            }
            let st = r.status();
            assert!(!st.running && st.error.contains("unplugged"), "{st:?}");
            let e = r.finish().expect_err("a lost radio is a failure");
            assert!(e.contains("unplugged"), "{e}");
        }
    }
}
