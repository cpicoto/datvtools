// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! Receives without being told the bandwidth or standard: looks for a signal on
//! `frequency_mhz` with [`crate::detect`], decodes it, and looks again when it goes away. Signals
//! on other frequencies are never decoded. Started with
//! [`HackRfDvbt::start_auto`](crate::HackRfDvbt::start_auto).
//!
//! - **Scan.** The radio runs at 18.29 Msps, tuned `tuning_offset_khz` above `frequency_mhz` as
//!   for one channel, which is wide enough for an 8 MHz channel and the noise on both sides. A
//!   signal counts when two results in a row, 0.25 s each, agree on it, and its centre is
//!   `frequency_mhz` as nearly as the demodulators need it ([`on_frequency`]).
//!   With `view_mhz` it takes in less, see [`scan_tune`].
//! - **Decode.** The radio is set up for a channel on `frequency_mhz`, with the settings it would have if
//!   it had been asked for ([`settings_for`]), so its DC spike is outside the channel. Without
//!   lock within [`lock_timeout`] the next bandwidth that fits is tried. A signal that did not
//!   lock with any of them is left alone for [`RETRY_SEC`].
//! - **Analogue television** (with `atv` in the settings) is looked for in the first samples of
//!   each of those 0.25 s ([`datv_atv::detect`]). Nothing else looks like it, so it goes first.
//! - **Lost.** Without lock for as long as `Standard::Auto` waits before it searches again,
//!   the scan starts over.
//!
//! A recording has one rate and one tuning, those `bandwidth_mhz`, `frequency_mhz` and
//! `tuning_offset_khz` give, as when it is decoded without this. It is not a radio, so no attempt costs any of it: each one starts where
//! the signal was found.
//!
//! All times are counted in samples: a recording gives the same result every time.
//!
//! Of the settings, `bandwidth_mhz` only says how a recording was made; it does not limit what
//! is looked for. `standard` does limit what is tried. `decimation` is not used.

use std::fs::File;
use std::io::{Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use datv_atv::detect::{detect as find_atv, Found, LOOK_SEC};
use datv_atv::{AtvMode, AM_WIDTH_MHZ, DEFAULT_WIDTH_MHZ};
use datv_dvbt::Complex32;

use crate::detect::{very_narrow_off_mhz, Signal, SignalFinder, BANDWIDTHS_MHZ};
use crate::device::{board_name, filter_above, HackRf, HackRfError, RxStream, Tune};
use crate::receiver::{
    cf32, half_occupied_hz, i8_samples, is_1_7, is_narrow, is_very_narrow, lock, native_rate, push,
    rate_hold_sec, read_samples, release_after, AtvChain, AtvOptions, Demods, Fe, HackRfSettings,
    IqFormat, LevelMeter, RateMeter, Shared, Standard, TsSink, LONGEST_T2_FRAME,
};
use crate::spectrum::SpectrumAnalyzer;

/// Distance kept between the DC spike and the edge of a channel.
const DC_GUARD_HZ: f64 = 100e3;
/// A signal that did not lock is tried again after this long.
pub const RETRY_SEC: f64 = 10.0;
/// Farthest the radio is tuned from `frequency_mhz` to scan: with more, an 8 MHz channel there
/// would not fit.
const MAX_SCAN_OFFSET_KHZ: f64 = 4000.0;

/// How long a bandwidth is tried without lock, in samples at its native rate: 3 s, but at least
/// ten of the longest DVB-T2 frames (10 s at 62.5 kHz, where a frame lasts 1 s; 50 s at 12.5 kHz, 125 s at 5 kHz). DVB-T2 locks
/// in two frames; DVB-T in the 2K mode in up to 450 000 samples, two thirds of the least here.
/// The 8K mode takes 1.6 million, so a channel in which it is seen gets three times as long.
pub fn lock_timeout(bandwidth_mhz: f64) -> u64 {
    (3.0 * native_rate(bandwidth_mhz)).max(10.0 * LONGEST_T2_FRAME) as u64
}

/// The radio settings to receive one channel: `base` with the channel, and the tuning offset and
/// rate changed only where the ones it has would leave the DC spike in the channel or put the
/// channel past the edge of the band.
pub fn settings_for(
    base: &HackRfSettings,
    frequency_mhz: f64,
    bandwidth_mhz: f64,
) -> HackRfSettings {
    let mut s = HackRfSettings {
        frequency_mhz,
        bandwidth_mhz,
        decimation: None,
        atv: None,
        ..base.clone()
    };
    let half = half_occupied_hz(bandwidth_mhz);
    let clear = (half + DC_GUARD_HZ) / 1e3;
    if s.tuning_offset_khz.abs() < clear {
        s.tuning_offset_khz = clear.copysign(s.tuning_offset_khz);
    }
    if !is_1_7(bandwidth_mhz) {
        let native = native_rate(bandwidth_mhz);
        let least = 2.0 * 1.1 * (s.tuning_offset_khz.abs() * 1e3 + half);
        let default = s.decimation();
        // a narrow channel's rate is only exact, and its filters only cheap, at multiples
        let step = if is_narrow(bandwidth_mhz) { default } else { 1 };
        let mut d = default;
        while native * (d as f64) < least {
            d += step;
        }
        s.decimation = (d != default).then_some(d);
    }
    s
}

/// The radio settings to scan around `base.frequency_mhz`.
pub fn scan_settings(base: &HackRfSettings) -> HackRfSettings {
    HackRfSettings {
        bandwidth_mhz: 8.0,
        decimation: Some(2),
        standard: Standard::Auto,
        atv: None,
        tuning_offset_khz: base
            .tuning_offset_khz
            .clamp(-MAX_SCAN_OFFSET_KHZ, MAX_SCAN_OFFSET_KHZ),
        ..base.clone()
    }
}

/// The radio settings to receive analogue television on `base.frequency_mhz`: `base` with the kind,
/// and the width and tuning that suit it.
pub fn atv_settings(base: &HackRfSettings, mode: AtvMode) -> HackRfSettings {
    let (bandwidth_mhz, tuning_offset_khz) = match mode {
        // as wide as the radio, whose DC offset is measured
        AtvMode::Fm => (DEFAULT_WIDTH_MHZ, 0.0),
        AtvMode::Am => (AM_WIDTH_MHZ, AM_OFFSET_KHZ),
    };
    HackRfSettings {
        bandwidth_mhz,
        tuning_offset_khz,
        atv: Some(AtvOptions {
            mode: Some(mode),
            ..base.atv.unwrap_or_default()
        }),
        ..base.clone()
    }
}

/// The HackRF is tuned this far from the carrier of an AM picture: below it, so that its DC
/// spike is beyond the cut sideband.
pub const AM_OFFSET_KHZ: f64 = -1750.0;

/// With a view, a channel of this width is found even where the view is narrower.
const LEAST_SCAN_MHZ: f64 = 2.0;
/// The sample rate of a scan is a multiple of this (the native rate of a 1 MHz channel).
const SCAN_RATE_STEP: f64 = 8e6 / 7.0;
/// Widest baseband filter for a sample rate, as a share of it: beyond, what the filter lets
/// through folds back into the band. (14 MHz at 18.29 Msps, the scan without a view.)
const FILTER_SHARE: f64 = 0.77;

/// The radio settings to scan: [`scan_settings`], and with `base.view_mhz` the lowest rate and the
/// narrowest filter that hold the view and the widest channel that fits in it around
/// `frequency_mhz`, with the noise beside it. So strong signals outside the view are kept from the
/// converter as far as the filter can. Never more than without a view.
pub fn scan_tune(base: &HackRfSettings) -> Result<(HackRfSettings, Tune), String> {
    let s = scan_settings(base);
    let mut t = s.tune()?;
    if let Some((from, to)) = base.view_mhz {
        let f = s.frequency_mhz;
        let room = 2.0 * (f - from).min(to - f) + 1e-6;
        let widest = BANDWIDTHS_MHZ
            .into_iter()
            .filter(|&bw| bw <= room)
            .fold(LEAST_SCAN_MHZ, f64::max);
        // the noise beside it, and a signal as far off as is accepted
        let half = 0.6 * widest + farthest_mhz(widest, f);
        let centre = f + s.tuning_offset_khz / 1e3;
        let reach = (centre - from.min(f - half)).max(to.max(f + half) - centre);
        let filter = filter_above(2.0 * reach * 1e6 * 1.1).min(t.filter_hz);
        let least = (f64::from(filter) / FILTER_SHARE).max(8e6);
        let steps = (least / SCAN_RATE_STEP - 1e-9).ceil() as u32;
        t.rate_hz = t.rate_hz.min(steps * 8_000_000);
        t.filter_hz = filter;
    }
    Ok((s, t))
}

/// How the samples were taken.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Capture {
    pub rate_hz: f64,
    /// The frequency in the middle, as the settings count (before the ppm correction).
    pub center_mhz: f64,
    /// The width around the middle in which the radio's noise is flat.
    pub filter_hz: u32,
}

impl Capture {
    pub(crate) fn new(s: &HackRfSettings, t: &Tune) -> Self {
        Self {
            rate_hz: f64::from(t.rate_hz) / f64::from(t.rate_div),
            center_mhz: s.frequency_mhz + s.tuning_offset_khz / 1e3,
            filter_hz: t.filter_hz,
        }
    }
}

/// What an [`Input`] has to give.
pub enum Samples {
    /// A buffer of whole samples: signed 8-bit I/Q, or 32-bit float I/Q ([`Input::is_f32`]).
    Data(Vec<u8>),
    /// None yet.
    Wait,
    End,
}

/// A radio or a recording.
pub trait Input: Send {
    /// For the status: the device or the file.
    fn name(&self) -> String;
    /// The samples are 32-bit floats, not signed 8-bit integers.
    fn is_f32(&self) -> bool {
        false
    }
    fn capture(&self) -> Capture;
    /// Whether channels of less than 62.5 kHz are looked for: the radio can be set up for them.
    fn very_narrow(&self) -> bool {
        false
    }
    /// The next samples; the error is one that ends the reception.
    fn next(&mut self) -> Result<Samples, String>;
    /// Sets a radio up for a channel of `bandwidth_mhz` on `base.frequency_mhz`, or to scan
    /// (`None`). The inner error is a channel this radio cannot be set up for, the outer one
    /// ends the reception. By default, what a HackRF needs, by way of [`Input::tune`].
    fn set_up(
        &mut self,
        base: &HackRfSettings,
        bandwidth_mhz: Option<f64>,
    ) -> Result<Result<(), String>, String> {
        let set = match bandwidth_mhz {
            Some(bw) => {
                let s = settings_for(base, base.frequency_mhz, bw);
                s.tune().map(|t| (s, t))
            }
            None => scan_tune(base),
        };
        match set {
            Ok((s, t)) => self.tune(&s, &t).map(Ok),
            Err(e) => Ok(Err(e)),
        }
    }
    /// Sets a radio up for analogue television on `base.frequency_mhz`; the errors are those of
    /// [`Input::set_up`]. By default, what a HackRF needs.
    fn set_up_atv(
        &mut self,
        base: &HackRfSettings,
        mode: AtvMode,
    ) -> Result<Result<(), String>, String> {
        let s = atv_settings(base, mode);
        match s.tune() {
            Ok(t) => self.tune(&s, &t).map(Ok),
            Err(e) => Ok(Err(e)),
        }
    }
    /// Sets a HackRF up. A recording stays as it is.
    fn tune(&mut self, _s: &HackRfSettings, _t: &Tune) -> Result<(), String> {
        Ok(())
    }
    /// A mark to come back to, on an input that can.
    fn mark(&mut self) -> Option<u64> {
        None
    }
    /// Continues from a mark.
    fn rewind(&mut self, _mark: u64) -> Result<(), String> {
        Ok(())
    }
    /// Failed USB transfers so far.
    fn transfer_errors(&self) -> u64 {
        0
    }
    /// Buffers lost so far because the PC fell behind.
    fn dropped(&self) -> u64 {
        0
    }
}

/// An IQ recording, read as fast as it is decoded or at the radio's pace.
pub struct FileInput {
    file: File,
    path: PathBuf,
    format: IqFormat,
    realtime: bool,
    repeat: bool,
    capture: Capture,
    started: Instant,
    sent: u64,
    /// Bytes read, on a file that can be read again from any place.
    pos: Option<u64>,
    /// See [`Input::very_narrow`].
    very_narrow: bool,
}

const FILE_CHUNK: usize = 262_144;

impl FileInput {
    pub(crate) fn open(
        settings: &HackRfSettings,
        path: PathBuf,
        format: IqFormat,
        realtime: bool,
        repeat: bool,
    ) -> Result<Self, HackRfError> {
        // the standard is what to look for, not what the recording is of
        let s = HackRfSettings {
            decimation: None,
            standard: Standard::Auto,
            ..settings.clone()
        };
        let tune = s.tune().map_err(HackRfError::Usb)?;
        Self::with_capture(Capture::new(&s, &tune), path, format, realtime, repeat)
            .map(Self::with_very_narrow)
    }

    /// A recording taken as `capture` says.
    pub fn with_capture(
        capture: Capture,
        path: PathBuf,
        format: IqFormat,
        realtime: bool,
        repeat: bool,
    ) -> Result<Self, HackRfError> {
        let bad = |e| HackRfError::Usb(format!("{}: {e}", path.display()));
        let file = File::open(&path).map_err(bad)?;
        let regular = file.metadata().map_err(bad)?.is_file();
        Ok(Self {
            file,
            format,
            realtime,
            repeat,
            capture,
            started: Instant::now(),
            sent: 0,
            pos: (regular && !realtime && !repeat).then_some(0),
            very_narrow: false,
            path,
        })
    }

    /// For a recording of a radio that takes the very narrow channels ([`Input::very_narrow`]).
    pub fn with_very_narrow(mut self) -> Self {
        self.very_narrow = true;
        self
    }
}

impl Input for FileInput {
    fn very_narrow(&self) -> bool {
        self.very_narrow
    }

    fn name(&self) -> String {
        self.path.display().to_string()
    }

    fn is_f32(&self) -> bool {
        self.format == IqFormat::Cf32
    }

    fn capture(&self) -> Capture {
        self.capture
    }

    fn next(&mut self) -> Result<Samples, String> {
        let size = if self.is_f32() { 8 } else { 2 };
        let failed = |e, p: &PathBuf| format!("cannot read {}: {e}", p.display());
        let mut buf = vec![0u8; FILE_CHUNK];
        let mut n =
            read_samples(&mut self.file, &mut buf, size).map_err(|e| failed(e, &self.path))?;
        if n == 0 && self.repeat {
            self.file = File::open(&self.path).map_err(|e| failed(e, &self.path))?;
            n = read_samples(&mut self.file, &mut buf, size).map_err(|e| failed(e, &self.path))?;
        }
        if n == 0 {
            return Ok(Samples::End);
        }
        buf.truncate(n);
        if self.format == IqFormat::Cu8 {
            buf.iter_mut().for_each(|b| *b ^= 0x80);
        }
        if let Some(p) = self.pos.as_mut() {
            *p += n as u64;
        }
        self.sent += (n / size) as u64;
        if self.realtime {
            let due = Duration::from_secs_f64(self.sent as f64 / self.capture.rate_hz);
            std::thread::sleep(due.saturating_sub(self.started.elapsed()));
        }
        Ok(Samples::Data(buf))
    }

    fn mark(&mut self) -> Option<u64> {
        self.pos
    }

    fn rewind(&mut self, mark: u64) -> Result<(), String> {
        self.file
            .seek(SeekFrom::Start(mark))
            .map_err(|e| format!("cannot read {}: {e}", self.path.display()))?;
        self.pos = Some(mark);
        Ok(())
    }
}

/// USB transfers of 256 KiB that wait for the DSP thread at most, so that a pause of the PC loses
/// no samples: 1.8 s at the 18.29 Msps of the scan. The memory (64 MiB) is only used while the
/// DSP is behind.
const QUEUED_TRANSFERS: usize = 256;

/// A HackRF, stopped and started again for every tuning.
pub(crate) struct RadioInput {
    shared: Arc<Shared>,
    name: String,
    stream: Option<RxStream>,
    rx: Receiver<Vec<u8>>,
    capture: Capture,
    /// Transfer errors of the streams before this one.
    errors: u64,
}

impl RadioInput {
    /// Opens the radio and starts to scan.
    pub(crate) fn open(
        settings: &HackRfSettings,
        shared: Arc<Shared>,
    ) -> Result<Self, HackRfError> {
        let (s, tune) = scan_tune(settings).map_err(HackRfError::Usb)?;
        let serial = Some(settings.serial.as_str()).filter(|s| !s.is_empty());
        let dev = HackRf::open(serial)?;
        let name = format!("{} {}", board_name(dev.board_id()), dev.serial());
        tracing::info!("[HackRF] {name} (firmware {})", dev.firmware());
        let (stream, rx) = Self::start(dev, &tune, &shared)?;
        Ok(Self {
            shared,
            name,
            stream: Some(stream),
            rx,
            capture: Capture::new(&s, &tune),
            errors: 0,
        })
    }

    fn start(
        mut dev: HackRf,
        tune: &Tune,
        shared: &Arc<Shared>,
    ) -> Result<(RxStream, Receiver<Vec<u8>>), HackRfError> {
        dev.apply(tune)?;
        tracing::info!(
            "[HackRF] {:.4} MHz, {:.4} Msps, filter {:.2} MHz, LNA {} VGA {} amp {}",
            tune.freq_hz as f64 / 1e6,
            f64::from(tune.rate_hz) / f64::from(tune.rate_div) / 1e6,
            f64::from(tune.filter_hz) / 1e6,
            tune.lna_db,
            tune.vga_db,
            tune.amp
        );
        let (tx, rx) = sync_channel(QUEUED_TRANSFERS);
        let sh = shared.clone();
        let stream = dev.start_rx(move |bytes| push(&tx, &sh, bytes.to_vec()))?;
        Ok((stream, rx))
    }
}

const RADIO_LOST: &str = "the HackRF stopped sending samples (unplugged?)";

impl Input for RadioInput {
    fn very_narrow(&self) -> bool {
        true
    }

    fn name(&self) -> String {
        self.name.clone()
    }

    fn capture(&self) -> Capture {
        self.capture
    }

    fn next(&mut self) -> Result<Samples, String> {
        match self.rx.recv_timeout(Duration::from_millis(250)) {
            Ok(b) => Ok(Samples::Data(b)),
            Err(RecvTimeoutError::Timeout) if !self.stream.as_ref().is_none_or(RxStream::lost) => {
                Ok(Samples::Wait)
            }
            Err(_) => Err(RADIO_LOST.into()),
        }
    }

    fn tune(&mut self, s: &HackRfSettings, t: &Tune) -> Result<(), String> {
        self.errors = self.transfer_errors();
        let dev = self
            .stream
            .take()
            .and_then(RxStream::into_device)
            .ok_or(RADIO_LOST)?;
        let (stream, rx) = Self::start(dev, t, &self.shared).map_err(|e| e.to_string())?;
        self.stream = Some(stream);
        self.rx = rx;
        self.capture = Capture::new(s, t);
        Ok(())
    }

    fn transfer_errors(&self) -> u64 {
        self.errors + self.stream.as_ref().map_or(0, RxStream::transfer_errors)
    }
}

/// Takes the DC offset out of the samples before a channel is cut out of them: a one-pole high
/// pass at [`DC_CUTOFF_HZ`].
///
/// Tuning the DC spike out of the channel is not enough for a wide one: there is no room to put
/// it beyond the front end's transition band too, and a spike stronger than the signal, 100 kHz
/// outside the channel, keeps the DVB-T receiver from finding the guard interval. In a recording
/// it can also be anywhere in the channel.
pub(crate) struct DcBlock {
    mean: Option<(f64, f64)>,
    k: f64,
}

/// Less than a carrier spacing in every channel from 125 kHz up.
const DC_CUTOFF_HZ: f64 = 50.0;

impl DcBlock {
    pub(crate) fn new(rate_hz: f64) -> Self {
        Self::with_cutoff(rate_hz, DC_CUTOFF_HZ)
    }

    /// For a channel of `bw` MHz. In a very narrow one the cut must be narrower too, as the radio may
    /// be tuned to its middle.
    pub(crate) fn for_channel(rate_hz: f64, bw: f64) -> Self {
        let share = if is_very_narrow(bw) { bw / 0.0625 } else { 1.0 };
        Self::with_cutoff(rate_hz, DC_CUTOFF_HZ * share)
    }

    fn with_cutoff(rate_hz: f64, hz: f64) -> Self {
        Self {
            mean: None,
            k: std::f64::consts::TAU * hz / rate_hz,
        }
    }

    pub(crate) fn process(&mut self, x: &mut [Complex32]) {
        // starts from the average of the first buffer, not from 0
        let (mut re, mut im) = self.mean.unwrap_or_else(|| {
            let n = x.len().max(1) as f64;
            let sum = x.iter().filter(|v| v.is_finite());
            let (a, b) = sum.fold((0.0, 0.0), |(a, b), v| {
                (a + f64::from(v.re), b + f64::from(v.im))
            });
            (a / n, b / n)
        });
        for v in x.iter_mut() {
            if v.is_finite() {
                re += self.k * (f64::from(v.re) - re);
                im += self.k * (f64::from(v.im) - im);
                *v -= Complex32::new(re as f32, im as f32);
            }
        }
        self.mean = Some((re, im));
    }
}

/// Measures the bit rate of a channel.
fn rate_meter(bw: f64) -> RateMeter {
    RateMeter::new(rate_hold_sec(native_rate(bw)), Instant::now())
}

/// One bandwidth to try, and the standard to look for in it.
type Try = (f64, Standard);

/// What to try for a signal, best first, given the standard asked for.
fn tries(s: &Signal, wanted: Standard) -> Vec<Try> {
    s.candidates
        .iter()
        .filter_map(|c| {
            let standard = match (wanted, c.standards.as_slice()) {
                (Standard::Auto, [only]) => *only,
                (Standard::Auto, _) => Standard::Auto,
                (w, l) if l.contains(&w) => w,
                _ => return None,
            };
            Some((c.bandwidth_mhz, standard))
        })
        .collect()
}

/// Whether a signal is on `frequency_mhz`: as far off as two radios can be apart, not as far as
/// another channel. The demodulators find a channel up to 55 kHz off, a narrow one up to 8 % of
/// its width; a very narrow one is brought to them.
pub(crate) fn on_frequency(s: &Signal, frequency_mhz: f64) -> bool {
    let bw = s.candidates.first().map_or(0.0, |c| c.bandwidth_mhz);
    (s.centre_mhz - frequency_mhz).abs() <= farthest_mhz(bw, frequency_mhz)
}

/// See [`on_frequency`].
fn farthest_mhz(bw: f64, frequency_mhz: f64) -> f64 {
    if is_very_narrow(bw) {
        return very_narrow_off_mhz(frequency_mhz);
    }
    (0.08 * bw).min(0.05)
}

/// Whether what is being decoded is no longer on the frequency asked for: a demodulator that
/// loses its signal may find another beside it. The margin is for the error of the scan's
/// measurement and for drift.
fn off_frequency(cfo_hz: f64, bw: f64, frequency_mhz: f64) -> bool {
    cfo_hz.abs() > 1.2e6 * farthest_mhz(bw, frequency_mhz)
}

/// The same signal, in two results.
fn same(a: &Signal, b: &Signal) -> bool {
    let w = a.occupied_mhz.max(b.occupied_mhz);
    (a.centre_mhz - b.centre_mhz).abs() < 0.1 * w
        && (a.occupied_mhz - b.occupied_mhz).abs() < 0.1 * w
}

/// The signal to decode now: the strongest one that has not failed; if all have, the one that
/// failed longest ago, once [`RETRY_SEC`] have passed.
fn choose<'a>(
    signals: &'a [Signal],
    failed: &[(Signal, f64)],
    wanted: Standard,
    now: f64,
) -> Option<&'a Signal> {
    let failed_at = |s: &Signal| failed.iter().find(|(f, _)| same(f, s)).map(|&(_, t)| t);
    let mut usable: Vec<&Signal> = signals
        .iter()
        .filter(|s| !tries(s, wanted).is_empty())
        .filter(|s| failed_at(s).is_none_or(|t| now - t >= RETRY_SEC))
        .collect();
    // stable: strongest first among those that never failed
    usable.sort_by(|a, b| {
        let t = |s: &Signal| failed_at(s).unwrap_or(f64::NEG_INFINITY);
        t(a).total_cmp(&t(b))
    });
    usable.first().copied()
}

/// Decoding one channel.
struct Attempt {
    signal: Signal,
    tries: Vec<Try>,
    /// Which of them this is.
    k: usize,
    /// Where the input was when the signal was confirmed, for an input that can go back.
    resume: Option<Resume>,
    dc: DcBlock,
    fe: Fe,
    demod: Demods,
    locked_once: bool,
    /// Samples at the native rate since the start or the last lock.
    unlocked: u64,
    lock_timeout: u64,
    release_after: u64,
    /// Results in a row without the signal, in a very narrow channel.
    unseen: u32,
}

/// A very narrow channel takes up to 50 s to give up (125 s at 5 kHz). When the signal is not in this many
/// spectra in a row (1 s each), something else has taken its place, or it was none.
const MOST_UNSEEN: u32 = 3;

/// Looks for signals in the samples of `input`, one FFT in four with `sparse`.
fn finder(input: &dyn Input, s: &HackRfSettings, sparse: bool, very_narrow: bool) -> SignalFinder {
    let c = input.capture();
    let usable = f64::from(c.filter_hz) / 1e6;
    let f = if sparse {
        SignalFinder::sparse(c.rate_hz, c.center_mhz, usable)
    } else {
        SignalFinder::new(c.rate_hz, c.center_mhz, usable)
    };
    if very_narrow && input.very_narrow() {
        f.near(s.frequency_mhz)
    } else {
        f
    }
}

#[derive(Clone, Copy)]
struct Resume {
    /// Where the signal was first seen.
    start: u64,
    /// Where scanning goes on if it cannot be decoded, and the clock there.
    scan: u64,
    clock: f64,
}

/// Receiving analogue television.
struct AtvAttempt {
    chain: AtvChain,
    mode: AtvMode,
    bandwidth_mhz: f64,
    resume: Option<Resume>,
    locked_once: bool,
    /// Seconds since the start or the last picture.
    unlocked: f64,
}

/// An analogue picture is there within a few fields, or not at all.
const ATV_TIMEOUT_SEC: f64 = 3.0;

struct Scan {
    /// The result before.
    before: Vec<Signal>,
    atv: Option<Found>,
    /// The marks where the period before and this one began.
    marks: [Option<u64>; 2],
}

enum Phase {
    Scan(Scan),
    Decode(Box<Attempt>),
    Atv(Box<AtvAttempt>),
}

/// The receiver behind [`HackRfDvbt::start_auto`](crate::HackRfDvbt::start_auto).
pub(crate) struct AutoReceiver {
    settings: HackRfSettings,
    input: Box<dyn Input>,
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    sink: TsSink,
    phase: Phase,
    finder: SignalFinder,
    analyzer: SpectrumAnalyzer,
    level: LevelMeter,
    meter: RateMeter,
    signals: Vec<Signal>,
    failed: Vec<(Signal, f64)>,
    /// When an analogue signal gave no picture.
    atv_failed: Option<f64>,
    /// The first samples of a period of the scan, to look for analogue television in.
    look: Vec<(f32, f32)>,
    /// Seconds of samples received.
    clock: f64,
    error: String,
}

impl AutoReceiver {
    pub(crate) fn new(
        settings: HackRfSettings,
        mut input: Box<dyn Input>,
        shared: Arc<Shared>,
        stop: Arc<AtomicBool>,
        sink: TsSink,
    ) -> Self {
        let c = input.capture();
        lock(&shared.status).source = input.name();
        let mark = input.mark();
        Self {
            phase: Phase::Scan(Scan {
                before: Vec::new(),
                atv: None,
                marks: [mark, mark],
            }),
            finder: finder(input.as_ref(), &settings, false, true),
            analyzer: SpectrumAnalyzer::with_view(
                c.rate_hz,
                c.center_mhz,
                settings.frequency_mhz,
                0.0,
                settings.view_mhz,
            ),
            level: LevelMeter::default(),
            meter: rate_meter(8.0),
            signals: Vec::new(),
            failed: Vec::new(),
            atv_failed: None,
            look: Vec::new(),
            clock: 0.0,
            error: String::new(),
            settings,
            input,
            shared,
            stop,
            sink,
        }
    }

    /// Until the input ends, something fails or `stop` is set.
    pub(crate) fn run(mut self) {
        if let Err(e) = self.receive() {
            tracing::warn!("[{}] {e}", self.shared.tag);
            self.shared.fail(&e);
            self.error = e;
        }
        // what was received until now belongs to the stream
        if let Phase::Atv(a) = &mut self.phase {
            let mut pkts = Vec::new();
            a.chain.finish(&mut pkts);
            if !pkts.is_empty() {
                (self.sink)(&pkts);
            }
        }
        self.publish(true);
    }

    fn receive(&mut self) -> Result<(), String> {
        let f32_input = self.input.is_f32();
        let mut x: Vec<Complex32> = Vec::new();
        let (mut nat, mut pkts) = (Vec::new(), Vec::new());
        let mut last_pub = Instant::now();
        while !self.stop.load(Ordering::Relaxed) {
            match self.input.next()? {
                Samples::Wait => {}
                Samples::End => {
                    if !self.at_end()? {
                        return Ok(());
                    }
                }
                Samples::Data(b) => {
                    nat.clear();
                    // (the finder knows digital signals only)
                    let digital = !matches!(self.phase, Phase::Atv(_));
                    let (samples, found) = if f32_input {
                        cf32(&b, &mut x);
                        self.level.add_f32(&x);
                        self.analyzer.feed_f32(&x);
                        let f = digital.then(|| self.finder.feed_f32(&x)).flatten();
                        (x.len(), f)
                    } else {
                        let iq: Vec<i8> = b.iter().map(|&v| v as i8).collect();
                        self.level.add_i8(&iq);
                        self.analyzer.feed_i8(&iq);
                        i8_samples(&iq, &mut x);
                        let f = digital.then(|| self.finder.feed_i8(&iq)).flatten();
                        (x.len(), f)
                    };
                    let seconds = samples as f64 / self.input.capture().rate_hz;
                    self.clock += seconds;
                    self.keep_to_look(&x);
                    if let Phase::Decode(a) = &mut self.phase {
                        a.dc.process(&mut x);
                        a.fe.process(&x, &mut nat);
                        a.demod.feed(&nat);
                        a.demod.take_packets(&mut pkts);
                        if a.demod.locked()
                            && off_frequency(
                                a.demod.cfo_hz(),
                                a.tries[a.k].0,
                                self.settings.frequency_mhz,
                            )
                        {
                            tracing::info!("[{}] now off the frequency: scanning", self.shared.tag);
                            pkts.clear();
                            self.scan()?;
                            continue;
                        }
                        if !pkts.is_empty() {
                            (self.sink)(&pkts);
                            self.meter.bytes += pkts.len() as u64;
                            pkts.clear();
                        }
                        if let Some(s) = found {
                            let there = s.iter().any(|s| same(s, &a.signal));
                            let missed = is_very_narrow(a.tries[a.k].0) && !there;
                            a.unseen = if missed { a.unseen + 1 } else { 0 };
                            self.signals = s;
                        }
                        self.watch_lock(nat.len() as u64)?;
                    } else if let Phase::Atv(a) = &mut self.phase {
                        a.chain.feed(&mut x, &mut pkts);
                        if !pkts.is_empty() {
                            (self.sink)(&pkts);
                            self.meter.bytes += pkts.len() as u64;
                            pkts.clear();
                        }
                        self.watch_picture(seconds)?;
                    } else if let Some(s) = found {
                        self.scanned(s)?;
                    }
                }
            }
            if last_pub.elapsed() >= Duration::from_millis(250) {
                last_pub = Instant::now();
                self.publish(false);
            }
        }
        Ok(())
    }

    /// While scanning: keeps the first samples of each period.
    fn keep_to_look(&mut self, x: &[Complex32]) {
        if self.settings.atv.is_some() && matches!(self.phase, Phase::Scan(_)) {
            let n = (LOOK_SEC * self.input.capture().rate_hz) as usize;
            let room = n.saturating_sub(self.look.len());
            self.look.extend(x.iter().take(room).map(|v| (v.re, v.im)));
        }
    }

    /// The analogue signal in the samples kept, if one is wanted and has not just failed.
    fn look_for_atv(&mut self) -> Option<Found> {
        let atv = self.settings.atv?;
        let look = std::mem::take(&mut self.look);
        if self.atv_failed.is_some_and(|t| self.clock - t < RETRY_SEC) {
            return None;
        }
        let c = self.input.capture();
        let offset_hz = (c.center_mhz - self.settings.frequency_mhz) * 1e6;
        let usable = f64::from(c.filter_hz).min(0.95 * c.rate_hz);
        find_atv(&look, c.rate_hz, offset_hz, usable)
            .filter(|f| atv.mode.is_none_or(|m| m == f.mode))
    }

    /// One result of the scan.
    fn scanned(&mut self, found: Vec<Signal>) -> Result<(), String> {
        let atv = self.look_for_atv();
        let only_atv = self.settings.atv.is_some_and(|a| a.mode.is_some());
        let mark = self.input.mark();
        let Phase::Scan(scan) = &mut self.phase else {
            return Ok(());
        };
        let mut steady: Vec<Signal> = found
            .iter()
            .filter(|s| on_frequency(s, self.settings.frequency_mhz))
            .filter(|s| scan.before.iter().any(|b| same(b, s)))
            .cloned()
            .collect();
        // several very narrow channels fit in the distance accepted: the nearest first
        let freq = self.settings.frequency_mhz;
        let distance = |s: &Signal| {
            let narrow = s.candidates.iter().any(|c| is_very_narrow(c.bandwidth_mhz));
            if narrow {
                (s.centre_mhz - freq).abs()
            } else {
                0.0
            }
        };
        steady.sort_by(|a, b| distance(a).total_cmp(&distance(b)));
        let start = scan.marks[0];
        scan.before.clone_from(&found);
        scan.marks = [scan.marks[1], mark];
        self.signals = found;
        // a picture is nothing else, so it goes first; like the others it has to be there twice
        let before = std::mem::replace(&mut scan.atv, atv);
        if let Some(f) = atv {
            if before != atv {
                return Ok(());
            }
            let resume = start.zip(mark).map(|(start, scan)| Resume {
                start,
                scan,
                clock: self.clock,
            });
            return self.attempt_atv(f, resume);
        }
        if only_atv {
            return Ok(());
        }
        let Some(s) = choose(&steady, &self.failed, self.settings.standard, self.clock) else {
            return Ok(());
        };
        tracing::info!(
            "[{}] signal at {:.4} MHz, {:.0} kHz wide, {:.1} dB over the noise",
            self.shared.tag,
            s.centre_mhz,
            s.occupied_mhz * 1e3,
            s.level_db
        );
        let resume = start.zip(mark).map(|(start, scan)| Resume {
            start,
            scan,
            clock: self.clock,
        });
        let s = s.clone();
        self.attempt(s, 0, resume)
    }

    /// Starts to receive the picture found; scans on when the radio cannot be set up for it.
    fn attempt_atv(&mut self, f: Found, resume: Option<Resume>) -> Result<(), String> {
        let tag = self.shared.tag;
        tracing::info!("[{tag}] {} found: {:?}", f.mode.name(), f.system);
        let set = self.input.set_up_atv(&self.settings, f.mode)?;
        let c = self.input.capture();
        let s = atv_settings(&self.settings, f.mode);
        let chain = match set.and_then(|()| AtvChain::new(&s, &c)) {
            Ok(chain) => chain,
            Err(e) => {
                tracing::warn!("[{tag}] not tried: {e}");
                self.atv_failed = Some(self.clock);
                return self.scan();
            }
        };
        if let Some(r) = resume {
            self.input.rewind(r.start)?;
        }
        self.phase = Phase::Atv(Box::new(AtvAttempt {
            chain,
            mode: f.mode,
            bandwidth_mhz: s.bandwidth_mhz.min(f64::from(c.filter_hz) / 1e6),
            resume,
            locked_once: false,
            unlocked: 0.0,
        }));
        self.signals.clear();
        self.retuned();
        Ok(())
    }

    /// After `seconds` more: are there still, or not yet, pictures?
    fn watch_picture(&mut self, seconds: f64) -> Result<(), String> {
        let Phase::Atv(a) = &mut self.phase else {
            return Ok(());
        };
        if a.chain.locked() {
            if !a.locked_once {
                a.locked_once = true;
                tracing::info!("[{}] {} picture", self.shared.tag, a.mode.name());
            }
            a.unlocked = 0.0;
            return Ok(());
        }
        a.unlocked += seconds;
        if a.unlocked < ATV_TIMEOUT_SEC {
            return Ok(());
        }
        if a.locked_once {
            tracing::info!("[{}] the picture is gone: scanning", self.shared.tag);
            return self.scan();
        }
        self.no_picture()
    }

    /// Goes back to scanning after a signal without a picture.
    fn no_picture(&mut self) -> Result<(), String> {
        tracing::info!("[{}] no picture", self.shared.tag);
        if let Phase::Atv(a) = &self.phase {
            if let Some(r) = a.resume {
                self.input.rewind(r.scan)?;
                self.clock = r.clock;
            }
        }
        self.atv_failed = Some(self.clock);
        self.scan()
    }

    /// Starts to decode `signal` with its first bandwidth from the `k`th on that the radio can
    /// be set up for; scans on when there is none left.
    fn attempt(&mut self, signal: Signal, k: usize, resume: Option<Resume>) -> Result<(), String> {
        let tries = tries(&signal, self.settings.standard);
        for (k, &(bw, standard)) in tries.iter().enumerate().skip(k) {
            let freq = self.settings.frequency_mhz;
            if let Err(e) = self.input.set_up(&self.settings, Some(bw))? {
                tracing::warn!("[{}] {bw} MHz not tried: {e}", self.shared.tag);
                continue;
            }
            if let Some(r) = resume {
                self.input.rewind(r.start)?;
            }
            tracing::info!("[{}] trying {bw} MHz", self.shared.tag);
            let c = self.input.capture();
            // the demodulators find a signal within 8 % of the width: a very narrow one is cut
            // out where it was seen
            let at_hz = if is_very_narrow(bw) {
                (signal.centre_mhz - freq) * 1e6
            } else {
                0.0
            };
            let offset_hz = (c.center_mhz - freq) * 1e6 - at_hz;
            self.phase = Phase::Decode(Box::new(Attempt {
                dc: DcBlock::for_channel(c.rate_hz, bw),
                fe: Fe::for_capture(bw, c.rate_hz, offset_hz),
                demod: Demods::new(standard, bw, self.settings.low_priority, self.shared.tag)
                    .centred(at_hz),
                locked_once: false,
                unlocked: 0,
                lock_timeout: lock_timeout(bw),
                release_after: release_after(native_rate(bw)),
                unseen: 0,
                signal,
                tries,
                k,
                resume,
            }));
            self.finder = finder(
                self.input.as_ref(),
                &self.settings,
                true,
                is_very_narrow(bw),
            );
            self.retuned();
            return Ok(());
        }
        // out of bandwidths
        tracing::info!(
            "[{}] no lock on the signal at {:.4} MHz",
            self.shared.tag,
            signal.centre_mhz
        );
        if let Some(r) = resume {
            self.input.rewind(r.scan)?;
            self.clock = r.clock;
        }
        self.failed.retain(|(f, _)| !same(f, &signal));
        self.failed.push((signal, self.clock));
        self.scan()
    }

    /// Goes back to scanning.
    fn scan(&mut self) -> Result<(), String> {
        self.input.set_up(&self.settings, None)??;
        self.look.clear();
        let mark = self.input.mark();
        self.phase = Phase::Scan(Scan {
            before: Vec::new(),
            atv: None,
            marks: [mark, mark],
        });
        self.finder = finder(self.input.as_ref(), &self.settings, false, true);
        self.retuned();
        Ok(())
    }

    fn retuned(&mut self) {
        let c = self.input.capture();
        let (freq, bw) = self.channel();
        let view = self.settings.view_mhz;
        self.analyzer = SpectrumAnalyzer::with_view(c.rate_hz, c.center_mhz, freq, bw, view);
        self.meter = rate_meter(if bw > 0.0 { bw } else { 8.0 });
        self.publish(false);
    }

    /// The channel being received: always on the frequency asked for; bandwidth 0 while scanning.
    fn channel(&self) -> (f64, f64) {
        let bw = match &self.phase {
            Phase::Scan(_) => 0.0,
            Phase::Decode(a) => a.tries[a.k].0,
            Phase::Atv(a) => a.bandwidth_mhz,
        };
        (self.settings.frequency_mhz, bw)
    }

    /// After `n` more samples at the native rate: is it still, or not yet, a lock?
    fn watch_lock(&mut self, n: u64) -> Result<(), String> {
        let Phase::Decode(a) = &mut self.phase else {
            return Ok(());
        };
        if a.demod.locked() {
            if !a.locked_once {
                a.locked_once = true;
                let signal = a.signal.clone();
                self.failed.retain(|(f, _)| !same(f, &signal));
                tracing::info!(
                    "[{}] locked at {:.4} MHz",
                    self.shared.tag,
                    signal.centre_mhz
                );
            }
            a.unlocked = 0;
            return Ok(());
        }
        a.unlocked += n;
        let gone = a.unseen >= MOST_UNSEEN;
        if a.locked_once && (gone || a.unlocked > a.release_after) {
            tracing::info!("[{}] the signal is gone: scanning", self.shared.tag);
            self.scan()
        } else if !a.locked_once
            && (gone
                || a.unlocked > a.lock_timeout
                    && (a.unlocked > 3 * a.lock_timeout || !a.demod.sees_long_symbols()))
        {
            self.try_next()
        } else {
            Ok(())
        }
    }

    fn try_next(&mut self) -> Result<(), String> {
        let Phase::Decode(a) = &self.phase else {
            return Ok(());
        };
        let (signal, k, resume) = (a.signal.clone(), a.k + 1, a.resume);
        self.attempt(signal, k, resume)
    }

    /// The end of a recording. Whether to go on: an attempt it cut short did not cost the rest
    /// of the recording.
    fn at_end(&mut self) -> Result<bool, String> {
        match &self.phase {
            Phase::Decode(a) if !a.locked_once && a.resume.is_some() => {
                self.try_next()?;
                Ok(true)
            }
            Phase::Atv(a) if !a.locked_once && a.resume.is_some() => {
                self.no_picture()?;
                Ok(true)
            }
            _ => {
                if let Some(s) = self.finder.finish() {
                    self.signals = s;
                }
                Ok(false)
            }
        }
    }

    pub(crate) fn publish(&mut self, ended: bool) {
        let (freq, bw) = self.channel();
        let c = self.input.capture();
        let mut s = lock(&self.shared.status);
        s.frequency_mhz = freq;
        s.bandwidth_mhz = bw;
        s.radio_rate = c.rate_hz;
        s.filter_hz = c.filter_hz;
        s.lna_db = self.settings.lna_db;
        s.vga_db = self.settings.vga_db;
        s.amp = self.settings.amp;
        self.level.publish(&mut s);
        if let Some(sp) = self.analyzer.take() {
            s.spectrum = Some(sp);
        }
        s.signals.clone_from(&self.signals);
        s.dropped_transfers = self.shared.dropped.load(Ordering::Relaxed) + self.input.dropped();
        s.transfer_errors = self.input.transfer_errors();
        s.hardware = None;
        match &self.phase {
            Phase::Atv(a) => {
                a.chain.fill_status(&mut s);
                s.clock_ppm = 0.0;
                s.bad_packets = 0;
                s.dvbt = Default::default();
                s.dvbt2 = None;
                if let Some(mbps) = self.meter.take(Instant::now()) {
                    s.ts_mbps = mbps;
                }
            }
            Phase::Decode(a) => {
                a.demod.fill_status(&mut s);
                if let Some(mbps) = self.meter.take(Instant::now()) {
                    s.ts_mbps = mbps;
                }
            }
            Phase::Scan(_) => {
                s.standard = "searching".into();
                s.ts_locked = false;
                s.tps.clear();
                s.snr_db = 0.0;
                s.cfo_hz = 0.0;
                s.clock_ppm = 0.0;
                s.ts_mbps = 0.0;
                s.ok_packets = 0;
                s.bad_packets = 0;
                s.reacquisitions = 0;
                s.dvbt = Default::default();
                s.dvbt2 = None;
            }
        }
        s.error.clone_from(&self.error);
        s.running = !ended;
    }
}

#[cfg(test)]
#[path = "../tests/common/mod.rs"]
mod common;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::Candidate;
    use crate::receiver::{HackRfStatus, HACKRF};
    use datv_dvbt::params::{NARROW_MHZ, VERY_NARROW_MHZ};
    use std::sync::Mutex;

    /// Whatever is found, the radio is set up with the DC spike and the band's edges outside the
    /// channel, and as it would be without `--auto` where that already does it.
    #[test]
    fn dc_and_the_band_edges_are_outside_every_channel() {
        for base_offset in [1750.0, -1750.0, 0.0, 300.0, 5000.0] {
            let base = HackRfSettings {
                tuning_offset_khz: base_offset,
                ..HackRfSettings::default()
            };
            let narrow = VERY_NARROW_MHZ.iter().chain(&NARROW_MHZ);
            for &bw in narrow.chain(&crate::detect::BANDWIDTHS_MHZ) {
                let s = settings_for(&base, 1265.0, bw);
                let t = match s.tune() {
                    Ok(t) => t,
                    // past what the radio can do: only with a far offset
                    Err(e) => {
                        assert!(base_offset == 5000.0 && bw >= 4.0, "{bw}: {e}");
                        continue;
                    }
                };
                let rate = f64::from(t.rate_hz) / f64::from(t.rate_div);
                let half = half_occupied_hz(bw);
                let off = s.tuning_offset_khz.abs() * 1e3;
                assert!(off >= half + DC_GUARD_HZ - 1e-3, "{bw}: DC inside");
                assert!(
                    (off + half) * 1.1 <= rate / 2.0 || is_1_7(bw),
                    "{bw}: {rate}"
                );
                assert!(off + half < f64::from(t.filter_hz) / 2.0, "{bw}");
                assert_eq!(s.tuning_offset_khz < 0.0, base_offset < 0.0);
                if base_offset == 1750.0 && bw <= 3.0 {
                    let plain = HackRfSettings {
                        frequency_mhz: 1265.0,
                        bandwidth_mhz: bw,
                        ..base.clone()
                    };
                    assert_eq!(s, plain);
                }
            }
            let t = scan_settings(&base).tune().expect("scan");
            assert_eq!((t.rate_hz, t.rate_div), (128_000_000, 7));
        }
    }

    /// A view makes the scan narrower, never wider, and leaves room for the channels that fit it.
    #[test]
    fn the_scan_follows_the_view() {
        let scan = |offset: f64, view| {
            let base = HackRfSettings {
                frequency_mhz: 437.75,
                tuning_offset_khz: offset,
                view_mhz: view,
                ..HackRfSettings::default()
            };
            scan_tune(&base)
                .map(|(_, t)| (f64::from(t.rate_hz) / 7e6, f64::from(t.filter_hz) / 1e6))
        };
        let (rate, filter) = scan(1750.0, None).expect("tune");
        assert!((rate - 128.0 / 7.0).abs() < 1e-6 && filter == 14.0);
        for offset in [1750.0, -1750.0] {
            let centre = 437.75 + offset / 1e3;
            for (from, to, widest) in [
                (436.75, 438.75, 2.0),
                (437.5, 438.0, 2.0),
                (435.5, 440.0, 4.0),
                (432.5, 441.5, 7.0),
            ] {
                let (rate, filter) = scan(offset, Some((from, to))).expect("tune");
                assert!((8.0..=128.0 / 7.0 + 1e-6).contains(&rate), "{rate}");
                assert!(filter <= 14.0 && filter <= 0.77 * rate + 1e-6);
                let (low, high) = (centre - filter / 2.0, centre + filter / 2.0);
                let half = 0.6 * widest;
                assert!(low <= from && to <= high, "{from}-{to}: {low}-{high}");
                assert!(low <= 437.75 - half && 437.75 + half <= high, "{from}-{to}");
            }
            let (rate, filter) = scan(offset, Some((436.75, 438.75))).expect("tune");
            assert!((rate - 64.0 / 7.0).abs() < 1e-6 && filter == 7.0);
            // more than the radio takes in without a view
            let wide = scan(offset, Some((400.0, 500.0))).expect("tune");
            assert_eq!(wide, scan(offset, None).expect("tune"));
        }
        for bad in [(438.0, 440.0), (439.0, 436.0), (f64::NAN, 440.0)] {
            assert!(scan(1750.0, Some(bad)).is_err());
        }
    }

    #[test]
    fn times_follow_the_channel() {
        let seconds = |bw: f64| lock_timeout(bw) as f64 / native_rate(bw);
        assert!((seconds(2.0) - 3.0).abs() < 1e-3);
        assert!((9.9..10.1).contains(&seconds(0.0625)));
        assert!((49.9..50.1).contains(&seconds(0.0125)));
        assert!((124.9..125.1).contains(&seconds(0.005)));
    }

    fn signal(centre_mhz: f64, bandwidth_mhz: f64, level_db: f64) -> Signal {
        Signal {
            centre_mhz,
            occupied_mhz: crate::detect::occupied_hz(bandwidth_mhz) / 1e6,
            level_db,
            candidates: vec![Candidate {
                bandwidth_mhz,
                standards: if is_1_7(bandwidth_mhz) {
                    vec![Standard::DvbT2]
                } else {
                    vec![Standard::DvbT, Standard::DvbT2]
                },
            }],
        }
    }

    #[test]
    fn a_failed_signal_stands_back() {
        let (a, b, c) = (
            signal(435.0, 2.0, 20.0),
            signal(438.0, 1.7, 10.0),
            signal(440.0, 1.0, 5.0),
        );
        let all = [a.clone(), b.clone(), c.clone()];
        let pick = |failed: &[(Signal, f64)], wanted, now| {
            choose(&all, failed, wanted, now).map(|s| s.centre_mhz)
        };
        assert_eq!(pick(&[], Standard::Auto, 0.0), Some(435.0));
        let failed = [(a.clone(), 1.0)];
        assert_eq!(pick(&failed, Standard::Auto, 50.0), Some(438.0));
        assert_eq!(pick(&failed, Standard::DvbT, 50.0), Some(440.0));
        let failed = [(a, 30.0), (b, 20.0), (c, 40.0)];
        assert_eq!(pick(&failed, Standard::Auto, 29.0), None);
        assert_eq!(pick(&failed, Standard::Auto, 60.0), Some(438.0));
        assert_eq!(tries(&all[0], Standard::Auto), [(2.0, Standard::Auto)]);
        assert_eq!(tries(&all[1], Standard::Auto), [(1.7, Standard::DvbT2)]);
        assert_eq!(tries(&all[0], Standard::DvbT2), [(2.0, Standard::DvbT2)]);
    }

    /// A radio in a world with some channels in it.
    struct SimRadio {
        /// Channel, frequency (MHz), level (dB), and during which tunings it is on the air.
        air: Vec<(common::Channel, f64, f64, std::ops::Range<usize>)>,
        ppm: f64,
        capture: Capture,
        samples: std::vec::IntoIter<i8>,
        tunes: Arc<Mutex<Vec<(HackRfSettings, Tune)>>>,
    }

    impl Input for SimRadio {
        fn name(&self) -> String {
            "simulated".into()
        }
        fn capture(&self) -> Capture {
            self.capture
        }
        fn next(&mut self) -> Result<Samples, String> {
            let b: Vec<u8> = (&mut self.samples)
                .take(FILE_CHUNK)
                .map(|v| v as u8)
                .collect();
            Ok(if b.is_empty() {
                Samples::End
            } else {
                Samples::Data(b)
            })
        }
        fn tune(&mut self, s: &HackRfSettings, t: &Tune) -> Result<(), String> {
            self.capture = Capture::new(s, t);
            // where a clock that runs `ppm` fast really puts it
            let center_hz = t.freq_hz as f64 * (1.0 + self.ppm * 1e-6);
            let now = self.tunes.lock().expect("lock").len();
            let parts: Vec<common::Part<'_>> = self
                .air
                .iter()
                .filter(|(.., on)| on.contains(&now))
                .map(|(channel, mhz, snr_db, _)| common::Part {
                    channel,
                    offset_hz: mhz * 1e6 - center_hz,
                    snr_db: *snr_db,
                    at: 0.0,
                })
                .filter(|p| p.offset_hz.abs() < self.capture.rate_hz / 2.0)
                .collect();
            let radio = common::Radio {
                rate: self.capture.rate_hz,
                dc: 20.0,
                ..common::Radio::default()
            };
            let seconds = if s.bandwidth_mhz < 8.0 { 3.3 } else { 0.7 };
            self.samples = common::capture(radio, &parts, seconds).into_iter();
            self.tunes
                .lock()
                .expect("lock")
                .push((s.clone(), t.clone()));
            Ok(())
        }
    }

    #[test]
    fn only_the_frequency_asked_for() {
        for (bw, near, far) in [
            (0.0125, 0.006, 0.0065),
            (0.0625, 0.0045, 0.006),
            (0.333, 0.025, 0.030),
            (2.0, 0.045, 0.060),
            (8.0, 0.045, 0.060),
        ] {
            for side in [-1.0, 1.0] {
                assert!(on_frequency(&signal(435.25 + side * near, bw, 9.0), 435.25));
                assert!(!on_frequency(&signal(435.25 + side * far, bw, 9.0), 435.25));
            }
        }
    }

    /// The radio side: a stronger signal on another frequency is left alone; on the one asked for
    /// it tries one that never locks, scans again, and goes on when an 8 MHz channel, too wide for
    /// the default settings, has taken its place. The clock error is taken into account throughout.
    #[test]
    fn the_radio_is_tuned_for_each_step() {
        // not a DVB signal: noise as wide as a 1 MHz channel (the conjugate of every other
        // symbol-sized stretch, which no demodulator follows)
        let mut never = common::dvbt(1.0, 3.4, "NEVER");
        let mut seed = 1u32;
        for c in never.iq.chunks_mut(300) {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let turn = Complex32::from_polar(1.0, (seed >> 16) as f32);
            c.iter_mut().for_each(|v| *v = v.conj() * turn);
        }
        let mut wide = common::dvbt(8.0, 1.0, "WIDE");
        wide.iq.iter_mut().for_each(|v| *v *= 0.8);
        let settings = HackRfSettings {
            frequency_mhz: 1265.0,
            ppm: 12.0,
            ..HackRfSettings::default()
        };
        let tunes = Arc::new(Mutex::new(Vec::new()));
        let mut radio = SimRadio {
            air: vec![
                (never, 1265.0, 18.0, 0..2),
                (wide, 1265.0, 15.0, 2..9),
                (common::dvbt(1.0, 3.4, "ELSEWHERE"), 1270.6, 25.0, 0..9),
            ],
            ppm: 12.0,
            capture: Capture {
                rate_hz: 1.0,
                center_mhz: 0.0,
                filter_hz: 0,
            },
            samples: Vec::new().into_iter(),
            tunes: tunes.clone(),
        };
        let scan = scan_settings(&settings);
        radio
            .tune(&scan, &scan.tune().expect("tune"))
            .expect("scan");
        let status = Arc::new(Mutex::new(HackRfStatus::default()));
        let got = Arc::new(Mutex::new(Vec::new()));
        let g2 = got.clone();
        let rx = AutoReceiver::new(
            settings,
            Box::new(radio),
            Shared::new(status.clone(), HACKRF),
            Arc::new(AtomicBool::new(false)),
            Box::new(move |p| g2.lock().expect("lock").extend_from_slice(p)),
        );
        rx.run();
        let tunes = tunes.lock().expect("lock").clone();
        let bws: Vec<f64> = tunes.iter().map(|(s, _)| s.bandwidth_mhz).collect();
        assert_eq!(bws, [8.0, 1.0, 8.0, 8.0], "{tunes:?}");
        assert_eq!(tunes[0], tunes[2], "back to the scan");
        let (s, t) = &tunes[3];
        assert!(tunes.iter().all(|(s, _)| s.frequency_mhz == 1265.0));
        assert!(s.tuning_offset_khz * 1e3 >= half_occupied_hz(8.0) + DC_GUARD_HZ - 1.0);
        assert_eq!((t.rate_hz, t.rate_div), (128_000_000, 7));
        let st = lock(&status).clone();
        assert!(st.ts_locked && st.bad_packets == 0, "{st:?}");
        let ts = got.lock().expect("lock").clone();
        assert!(ts.chunks(188).any(|p| p.windows(4).any(|w| w == b"WIDE")));
        assert!(!ts.windows(9).any(|w| w == b"ELSEWHERE"));
    }

    /// The HackRF with analogue television on its frequency: scans, is tuned for the kind found,
    /// and scans again when the picture ends.
    #[test]
    fn the_radio_is_tuned_for_a_picture() {
        struct Tv {
            air: Vec<(f32, f32)>,
            capture: Capture,
            samples: std::vec::IntoIter<u8>,
            tunes: Arc<Mutex<Vec<Tune>>>,
        }
        impl Input for Tv {
            fn name(&self) -> String {
                "simulated".into()
            }
            fn capture(&self) -> Capture {
                self.capture
            }
            fn next(&mut self) -> Result<Samples, String> {
                let b: Vec<u8> = (&mut self.samples).take(FILE_CHUNK).collect();
                Ok(if b.is_empty() {
                    Samples::End
                } else {
                    Samples::Data(b)
                })
            }
            fn tune(&mut self, s: &HackRfSettings, t: &Tune) -> Result<(), String> {
                self.capture = Capture::new(s, t);
                let mut tunes = self.tunes.lock().expect("lock");
                tunes.push(t.clone());
                let offset_hz = (self.capture.center_mhz - s.frequency_mhz) * 1e6;
                let mut x = Vec::new();
                if tunes.len() < 3 {
                    x = datv_atv::gen::at_rate(&self.air, self.capture.rate_hz, offset_hz);
                }
                if tunes.len() == 2 {
                    // off the air for longer than it waits
                    let quiet = (3.6 * self.capture.rate_hz) as usize;
                    x.resize(x.len() + quiet, (0.01, 0.0));
                }
                self.samples = datv_atv::gen::cs8(&x).into_iter();
                Ok(())
            }
        }
        let signal = datv_atv::gen::TestSignal {
            sound: Some((4.5, 25.0)),
            deviation_mhz: 3.0,
            ..datv_atv::gen::TestSignal::new(datv_atv::System::Ntsc)
        };
        for (air, tuned) in [
            (signal.fm(0.6), 1_255_000_000),
            (signal.am(0.6, false), 1_253_250_000),
        ] {
            let settings = HackRfSettings {
                frequency_mhz: 1255.0,
                atv: Some(AtvOptions::default()),
                ..HackRfSettings::default()
            };
            let tunes = Arc::new(Mutex::new(Vec::new()));
            let mut radio = Tv {
                air,
                capture: Capture {
                    rate_hz: 1.0,
                    center_mhz: 0.0,
                    filter_hz: 0,
                },
                samples: Vec::new().into_iter(),
                tunes: tunes.clone(),
            };
            let (s, t) = scan_tune(&settings).expect("scan");
            radio.tune(&s, &t).expect("scan");
            let bytes = Arc::new(Mutex::new(0));
            let b2 = bytes.clone();
            AutoReceiver::new(
                settings,
                Box::new(radio),
                Shared::new(Arc::default(), HACKRF),
                Arc::new(AtomicBool::new(false)),
                Box::new(move |p| *b2.lock().expect("lock") += p.len()),
            )
            .run();
            let got = tunes.lock().expect("lock");
            assert_eq!(got.len(), 3, "{got:?}");
            assert_eq!(got[0], got[2], "back to the scan");
            assert_eq!((got[1].freq_hz, got[1].rate_hz), (tuned, 20_000_000));
            assert!(*bytes.lock().expect("lock") > 300_000);
        }
    }

    /// Losing the radio ends the reception with an error.
    #[test]
    fn a_lost_radio_is_a_failure() {
        let (_tx, rx) = sync_channel(1);
        let status = Arc::new(Mutex::new(HackRfStatus::default()));
        let shared = Shared::new(status.clone(), HACKRF);
        let s = scan_settings(&HackRfSettings::default());
        let radio = RadioInput {
            shared: shared.clone(),
            name: "radio".into(),
            stream: Some(RxStream::lost_for_test()),
            rx,
            capture: Capture::new(&s, &s.tune().expect("tune")),
            errors: 0,
        };
        let stop = Arc::new(AtomicBool::new(false));
        AutoReceiver::new(s, Box::new(radio), shared.clone(), stop, Box::new(|_| {})).run();
        let st = lock(&status).clone();
        assert!(!st.running && st.error.contains("unplugged"), "{st:?}");
        assert!(shared.failure().is_some_and(|e| e.contains("unplugged")));
    }
}
