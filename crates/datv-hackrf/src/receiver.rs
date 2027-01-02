// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto (datvrepeater). Uses the DVB-T port of OnAir by Kristijonas Adomaitis - https://on-air.dev

//! The HackRF DVB-T / DVB-T2 receiver: HackRF (or an IQ recording) -> front end -> DVB-T or
//! DVB-T2 demodulator -> 188-byte transport packets, on two threads (USB reader and DSP) joined
//! by a bounded queue. A DSP thread that falls behind loses whole USB transfers (counted), never
//! blocks the radio. With [`Standard::Auto`] both demodulators search until one locks.

use std::fs::File;
use std::io::{BufWriter, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use datv_atv::{AtvMode, AtvReceiver, AtvSettings, Sound};
use datv_dvbt::frontend::{decimation_for, FrontEnd};
use datv_dvbt::params::{
    carriers_k, exact_bw_mhz, narrow_channel, native_rate_hz, very_narrow_channel, MODE_2K, MODE_8K,
};
use datv_dvbt::{DvbtReceiver, RxStatus};
use datv_dvbt2::frontend::T2FrontEnd;
use datv_dvbt2::{Dvbt2Receiver, T2Status};
use serde::{Deserialize, Serialize};

/// Which transmission standard to receive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, clap::ValueEnum)]
pub enum Standard {
    /// Search for both; keep the first that locks (DVB-T2 only at 1.7 MHz).
    #[default]
    Auto,
    /// DVB-T (EN 300 744).
    #[serde(rename = "DVB-T")]
    #[value(name = "t")]
    DvbT,
    /// DVB-T2 (EN 302 755) as the WW7ATS firmware sends it: 2K, one PLP, 16200-bit frames.
    #[serde(rename = "DVB-T2")]
    #[value(name = "t2")]
    DvbT2,
}

/// DVB-T has no 1.7 MHz channel; DVB-T2 does, at 131/71 Msps.
pub(crate) fn is_1_7(bw: f64) -> bool {
    (bw - 1.7).abs() < 1e-9
}

/// The narrow channels of the tezuka firmware, 62.5 to 667 kHz (DVB-T or DVB-T2), and the very
/// narrow ones.
pub(crate) fn is_narrow(bw: f64) -> bool {
    narrow_channel(bw).is_some() || is_very_narrow(bw)
}

/// 5 to 50 kHz: not every radio takes them ([`Input::very_narrow`]). Two radios can be farther apart than the demodulators
/// follow in them, so the front end is moved to where the signal is seen.
pub(crate) fn is_very_narrow(bw: f64) -> bool {
    very_narrow_channel(bw).is_some()
}

/// A bandwidth every receiver takes: 1 to 8 MHz, or a narrow channel of 62.5 kHz or more.
pub fn bandwidth_ok(bw: f64) -> bool {
    (1.0..=8.0).contains(&bw) || narrow_channel(bw).is_some()
}

/// Default radio rate / native rate of a narrow channel. It gives 64/7 = 9.14 Msps for all of them,
/// and is a power of two, or that times 3 or 5, so the front end is a cascade of half-band stages.
fn narrow_decimation(bw: f64) -> usize {
    (8.0 / exact_bw_mhz(bw)).round() as usize
}

use crate::auto::{
    on_frequency, AutoReceiver, Capture, DcBlock, FileInput, Input, RadioInput, Samples,
};
use crate::detect::{Signal, SignalFinder};
use crate::device::{board_name, filter_above, HackRf, HackRfError, RxStream, Tune};
use crate::spectrum::{Spectrum, SpectrumAnalyzer};

/// Receiver settings (`hackrf_<id>.json` in the config folder).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct HackRfSettings {
    /// Channel centre (MHz).
    pub frequency_mhz: f64,
    /// Channel bandwidth (MHz): 1 .. 8 (2 for the 435.25 MHz amateur channel), or a narrow
    /// channel: 0.005, 0.0125, 0.025, 0.03125, 0.05, 0.0625, 0.125, 0.25, 0.333, 0.5 or 0.667.
    pub bandwidth_mhz: f64,
    /// LNA (IF) gain 0..40 dB.
    pub lna_db: u32,
    /// VGA (baseband) gain 0..62 dB.
    pub vga_db: u32,
    /// The 14 dB RF amplifier.
    pub amp: bool,
    /// Antenna power (bias tee).
    pub bias_tee: bool,
    /// The radio is tuned this far above the channel so its DC spike falls outside it (kHz).
    pub tuning_offset_khz: f64,
    /// Radio clock error to correct (ppm, positive = the radio runs fast).
    pub ppm: f64,
    /// Serial number (or its end) of the HackRF to use; empty = the first one.
    pub serial: String,
    /// Deliver the low-priority stream of a hierarchical transmission (DVB-T).
    pub low_priority: bool,
    /// `Auto` (default), `DVB-T` or `DVB-T2`.
    pub standard: Standard,
    /// datvrepeater: whole-TS UDP forward `ip:port` (OBS media source etc.); empty = off.
    /// Same meaning as `TsForwardEndpoint` in the LibreSDR settings.
    pub ts_forward_endpoint: String,
    /// datvrepeater: per-program forward host (blank = 127.0.0.1).
    pub program_forward_host: String,
    /// datvrepeater: per-program forward base port (0 = off).
    pub program_forward_base_port: i32,
    /// Radio rate / native rate; `None` = the default (the lowest giving 8 Msps or more).
    /// Not used at 1.7 MHz. Left out of the settings file when `None`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decimation: Option<usize>,
    /// Receive analogue television: instead of DVB-T and DVB-T2, or, when the signal is to be found
    /// and no `mode` is given, too. For FM `bandwidth_mhz` is the width of the channel filter; for
    /// AM it is not used. Not in the settings file.
    #[serde(skip)]
    pub atv: Option<AtvOptions>,
    /// The frequencies wanted in the status's spectrum (from, to; MHz), around `frequency_mhz`;
    /// `None` = all the radio takes in. While [`HackRfDvbt::start_auto`] looks for a signal, the
    /// radio takes in no more than it needs for them. Not in the settings file.
    #[serde(skip)]
    pub view_mhz: Option<(f64, f64)>,
}

/// What there is to choose for analogue television.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AtvOptions {
    /// `None`: whichever is found. Only [`HackRfDvbt::start_auto`] can do that.
    pub mode: Option<AtvMode>,
    /// The sound subcarrier.
    pub sound: Sound,
    /// Bit rate of the video in the transport stream (kbit/s).
    pub video_kbps: u32,
}

impl AtvOptions {
    /// Whether these can be used on a channel of `width_mhz`.
    pub fn check(&self, mode: AtvMode, width_mhz: f64) -> Result<(), String> {
        let (widths, rates) = (datv_atv::WIDTH_MHZ, datv_atv::VIDEO_KBPS);
        if mode == AtvMode::Fm && !widths.contains(&width_mhz) {
            return Err(format!(
                "a bandwidth of {width_mhz} MHz is outside {}..{} for FM-ATV",
                widths.start(),
                widths.end()
            ));
        }
        if !rates.contains(&self.video_kbps) {
            return Err(format!(
                "a video bit rate of {} kbit/s is outside {}..{}",
                self.video_kbps,
                rates.start(),
                rates.end()
            ));
        }
        Ok(())
    }
}

/// What `--standard` takes: the digital standards ([`Standard`]) and the analogue ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Wanted {
    /// Search for DVB-T and DVB-T2; keep the first that locks (DVB-T2 only at 1.7 MHz). With
    /// --auto also for FM-ATV and AM-ATV.
    Auto,
    /// DVB-T (EN 300 744).
    T,
    /// DVB-T2 (EN 302 755) as the WW7ATS firmware sends it: 2K, one PLP, 16200-bit frames.
    T2,
    /// Analogue FM-ATV, as the Icom IC-905 sends it: NTSC or PAL on FM.
    Fm,
    /// Analogue AM-ATV: NTSC or PAL with negative or positive modulation.
    Am,
}

impl Wanted {
    pub fn digital(self) -> Standard {
        match self {
            Wanted::T => Standard::DvbT,
            Wanted::T2 => Standard::DvbT2,
            _ => Standard::Auto,
        }
    }

    pub fn mode(self) -> Option<AtvMode> {
        match self {
            Wanted::Fm => Some(AtvMode::Fm),
            Wanted::Am => Some(AtvMode::Am),
            _ => None,
        }
    }

    /// The analogue part of the settings; `None` where there is none. `auto`: the signal is to be
    /// found.
    pub fn atv(self, auto: bool, sound: Sound, video_kbps: u32) -> Option<AtvOptions> {
        (self.mode().is_some() || auto && self == Wanted::Auto).then_some(AtvOptions {
            mode: self.mode(),
            sound,
            video_kbps,
        })
    }
}

impl Default for AtvOptions {
    fn default() -> Self {
        Self {
            mode: None,
            sound: Sound::Auto,
            video_kbps: datv_atv::DEFAULT_VIDEO_KBPS,
        }
    }
}

impl Default for HackRfSettings {
    fn default() -> Self {
        Self {
            frequency_mhz: 435.25,
            bandwidth_mhz: 2.0,
            lna_db: 32,
            vga_db: 24,
            amp: false,
            bias_tee: false,
            tuning_offset_khz: 1750.0,
            ppm: 0.0,
            serial: String::new(),
            low_priority: false,
            standard: Standard::Auto,
            ts_forward_endpoint: String::new(),
            program_forward_host: String::new(),
            program_forward_base_port: 0,
            decimation: None,
            atv: None,
            view_mhz: None,
        }
    }
}

impl HackRfSettings {
    /// File name in the config folder.
    pub fn file_name(device_id: &str) -> String {
        format!("hackrf_{device_id}.json")
    }

    /// Loads `<dir>/hackrf_<id>.json`, or the defaults (written back so they can be edited).
    pub fn load_or_default(dir: &std::path::Path, device_id: &str) -> Self {
        let path = dir.join(Self::file_name(device_id));
        match std::fs::read_to_string(&path) {
            Ok(t) => serde_json::from_str(t.trim_start_matches('\u{feff}')).unwrap_or_else(|e| {
                tracing::warn!("[HackRF] {}: {e} - using defaults", path.display());
                Self::default()
            }),
            Err(_) => {
                let s = Self::default();
                if let Ok(j) = serde_json::to_string_pretty(&s) {
                    let _ = std::fs::write(&path, j);
                }
                s
            }
        }
    }

    /// Radio rate / native rate (1.7 MHz: none, the front end resamples from 8 Msps).
    pub fn decimation(&self) -> usize {
        self.decimation.unwrap_or_else(|| {
            if is_narrow(self.bandwidth_mhz) {
                narrow_decimation(self.bandwidth_mhz)
            } else {
                decimation_for(self.bandwidth_mhz, 8e6)
            }
        })
    }

    /// The standard to receive, given the bandwidth.
    pub fn effective_standard(&self) -> Result<Standard, String> {
        if is_1_7(self.bandwidth_mhz) {
            return match self.standard {
                Standard::DvbT => Err("DVB-T has no 1.7 MHz channel".into()),
                _ => Ok(Standard::DvbT2),
            };
        }
        Ok(self.standard)
    }

    /// The radio settings these give.
    pub fn tune(&self) -> Result<Tune, String> {
        if let Some((atv, mode)) = self.atv.as_ref().and_then(|a| Some((a, a.mode?))) {
            return self.atv_tune(atv, mode);
        }
        if !bandwidth_ok(self.bandwidth_mhz) && !is_very_narrow(self.bandwidth_mhz) {
            return Err(format!(
                "bandwidth {} MHz is outside 1..8 and not a narrow channel (0.005, 0.0125, 0.025, 0.03125, 0.05, 0.0625, 0.125, 0.25, 0.333, 0.5, 0.667)",
                self.bandwidth_mhz
            ));
        }
        self.effective_standard()?;
        if let Some((from, to)) = self.view_mhz {
            let f = self.frequency_mhz;
            if !(from.is_finite() && to.is_finite() && from < f && f < to) {
                return Err(format!(
                    "the view from {from} to {to} MHz does not have the frequency {f} MHz inside it"
                ));
            }
        }
        if let Some(d) = self.decimation {
            if d == 0 {
                return Err("decimation 0".into());
            }
            // 1.7 MHz always runs at 8 Msps: the decimation is not used there
            if !is_1_7(self.bandwidth_mhz) {
                let rate = native_rate_hz(self.bandwidth_mhz) * d as f64;
                let edge =
                    self.tuning_offset_khz.abs() * 1e3 + half_occupied_hz(self.bandwidth_mhz);
                if rate > 20e6 {
                    return Err(format!(
                        "decimation {d} at {} MHz gives {:.3} Msps; the HackRF takes up to 20",
                        self.bandwidth_mhz,
                        rate / 1e6
                    ));
                }
                if edge * 1.1 > rate / 2.0 {
                    return Err(format!(
                        "decimation {d} at {} MHz gives {:.3} Msps, too little for the channel {} kHz off the radio",
                        self.bandwidth_mhz,
                        rate / 1e6,
                        self.tuning_offset_khz
                    ));
                }
            }
        }
        let d = self.decimation() as f64;
        // radio rate = bw * 8/7 MHz * d = (bw * 8e6 * d) / 7; 1.7 MHz: 8 Msps, resampled
        let (num, div) = if is_1_7(self.bandwidth_mhz) {
            (8e6, 1)
        } else {
            (exact_bw_mhz(self.bandwidth_mhz) * 8e6 * d, 7)
        };
        if (num - num.round()).abs() > 1e-3 || num > u32::MAX as f64 {
            return Err(format!(
                "bandwidth {} MHz gives no exact sample rate",
                self.bandwidth_mhz
            ));
        }
        let freq_hz = self.radio_hz()?;
        let half_occupied = half_occupied_hz(self.bandwidth_mhz);
        let need = 2.0 * (self.tuning_offset_khz.abs() * 1e3 + half_occupied) * 1.1;
        Ok(Tune {
            freq_hz,
            rate_hz: num.round() as u32,
            rate_div: div,
            filter_hz: filter_above(need),
            lna_db: self.lna_db,
            vga_db: self.vga_db,
            amp: self.amp,
            bias_tee: self.bias_tee,
        })
    }
}

impl HackRfSettings {
    /// What the radio is tuned to, its clock error taken into account.
    fn radio_hz(&self) -> Result<u64, String> {
        let corr = 1.0 - self.ppm * 1e-6;
        let freq = (self.frequency_mhz * 1e6 + self.tuning_offset_khz * 1e3) * corr;
        if !(1e6..=6e9).contains(&freq) {
            return Err(format!(
                "frequency {} MHz is outside the HackRF's range",
                self.frequency_mhz
            ));
        }
        Ok(freq.round() as u64)
    }

    /// The radio settings for analogue television: always 20 Msps, the most a HackRF does.
    fn atv_tune(&self, atv: &AtvOptions, mode: AtvMode) -> Result<Tune, String> {
        atv.check(mode, self.bandwidth_mhz)?;
        let offset = self.tuning_offset_khz * 1e3;
        let need = match mode {
            AtvMode::Fm => 2.0 * offset.abs() + self.bandwidth_mhz * 1e6,
            // from the cut sideband to the highest sound carrier
            AtvMode::Am => 2.0 * (0.75e6 + offset).max(6.7e6 - offset),
        };
        // (not finite is too much, too)
        if need.is_nan() || need > datv_atv::RATE_HZ {
            return Err(format!(
                "an {} signal of {} MHz, {} kHz off the radio, does not fit in its {} Msps",
                mode.name(),
                self.bandwidth_mhz,
                self.tuning_offset_khz,
                datv_atv::RATE_HZ / 1e6
            ));
        }
        Ok(Tune {
            freq_hz: self.radio_hz()?,
            rate_hz: datv_atv::RATE_HZ as u32,
            rate_div: 1,
            filter_hz: filter_above(need),
            lna_db: self.lna_db,
            vga_db: self.vga_db,
            amp: self.amp,
            bias_tee: self.bias_tee,
        })
    }
}

/// Half the occupied bandwidth of a channel (the widest mode of either standard).
pub(crate) fn half_occupied_hz(bw: f64) -> f64 {
    if is_1_7(bw) {
        1705.0 * datv_dvbt2::native_rate_hz(bw) / 2048.0 / 2.0
    } else {
        carriers_k(MODE_8K) as f64 * native_rate_hz(bw) / 8192.0 / 2.0
    }
}

/// Format of an IQ recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
pub enum IqFormat {
    /// Signed 8-bit I/Q (HackRF, `hackrf_transfer`).
    Cs8,
    /// Unsigned 8-bit I/Q (RTL-SDR).
    Cu8,
    /// 32-bit float I/Q.
    Cf32,
}

/// Where the samples come from.
#[derive(Debug, Clone)]
pub enum Source {
    /// A HackRF.
    HackRf,
    /// An IQ recording at the radio rate the settings give (`decimation x native`), tuned the
    /// same way (`tuning_offset_khz` above the channel). `realtime` paces it like a radio.
    File {
        path: PathBuf,
        format: IqFormat,
        realtime: bool,
        repeat: bool,
    },
}

/// Status of the whole chain.
#[derive(Debug, Clone, Default, Serialize)]
pub struct HackRfStatus {
    /// `HackRF One <serial>` or the file name.
    pub source: String,
    /// The radio is streaming.
    pub running: bool,
    /// Why it is not, or the last problem.
    pub error: String,
    pub frequency_mhz: f64,
    pub bandwidth_mhz: f64,
    pub radio_rate: f64,
    pub filter_hz: u32,
    pub lna_db: u32,
    pub vga_db: u32,
    pub amp: bool,
    /// Input level (dBFS of the 8-bit samples, 0 = full scale sine).
    pub input_dbfs: f64,
    /// Fraction of samples at the ADC rails (overload when above about 0.001).
    pub clip_fraction: f64,
    /// USB transfers dropped because the DSP fell behind.
    pub dropped_transfers: u64,
    pub transfer_errors: u64,
    /// DVB-T receiver state.
    #[serde(skip)]
    pub dvbt: RxStatus,
    /// DVB-T2 receiver state (when that receiver runs).
    #[serde(skip)]
    pub dvbt2: Option<T2Status>,
    /// The standard received: `DVB-T`, `DVB-T2`, or `searching` (auto, nothing locked yet).
    pub standard: String,
    /// TPS (DVB-T) or L1 (DVB-T2) decoded and TS flowing.
    pub ts_locked: bool,
    /// Short text of the parameters, e.g. `2K GI 1/4 QPSK FEC 1/2` or
    /// `DVB-T2 2K 16-QAM 2/3 GI 1/8 PP2 16 blocks/frame`.
    pub tps: String,
    pub snr_db: f64,
    pub cfo_hz: f64,
    pub clock_ppm: f64,
    pub ts_mbps: f64,
    pub ok_packets: u64,
    pub bad_packets: u64,
    pub reacquisitions: u64,
    /// The radio input's spectrum, averaged over the last status period (about 250 ms).
    pub spectrum: Option<Spectrum>,
    /// The signals found in the radio input, strongest first (see [`crate::detect`]).
    pub signals: Vec<Signal>,
    /// Fields added since the status became an interface (docs/STATUS.md).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hardware: Option<Hardware>,
}

/// Status fields of this receiver only.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Hardware {
    pub atv: AtvFields,
}

/// What only an analogue signal has. All 0, `false` or null without one.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct AtvFields {
    /// From sync tip to peak white (MHz); 0 for AM.
    pub deviation_mhz: f64,
    /// Sent with the sync at the high frequency, or on AM where the carrier is weakest.
    pub inverted: bool,
    pub colour: bool,
    /// The sound subcarrier heard (MHz), and its peak deviation (kHz).
    pub sound_mhz: Option<f64>,
    pub sound_deviation_khz: f64,
    /// Width of the channel filter now (MHz): narrower than asked for when only that gives a
    /// picture.
    pub filter_mhz: f64,
}

/// Callback for decoded transport packets (whole 188-byte packets, may be several).
pub type TsSink = Box<dyn FnMut(&[u8]) + Send>;

/// USB transfers of 256 KiB that wait for the DSP thread at most: 3.7 s at 9.14 Msps. The memory
/// (64 MiB) is only used while the DSP is behind.
const QUEUED_TRANSFERS: usize = 256;

/// The HackRF's name in the log messages.
pub(crate) const HACKRF: &str = "HackRF";

/// A running HackRF DVB-T receiver. Dropping it stops everything.
pub struct HackRfDvbt {
    status: Arc<Mutex<HackRfStatus>>,
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

pub(crate) struct Shared {
    pub(crate) status: Arc<Mutex<HackRfStatus>>,
    pub(crate) dropped: AtomicU64,
    /// Failed USB transfers of an [`Input`] that a thread of its own reads.
    transfer_errors: AtomicU64,
    /// The radio's name in the log messages.
    pub(crate) tag: &'static str,
    /// The first failure that cost input or output (see [`HackRfDvbt::finish`]).
    failure: Mutex<Option<String>>,
}

impl Shared {
    pub(crate) fn new(status: Arc<Mutex<HackRfStatus>>, tag: &'static str) -> Arc<Self> {
        Arc::new(Self {
            status,
            dropped: AtomicU64::new(0),
            transfer_errors: AtomicU64::new(0),
            tag,
            failure: Mutex::new(None),
        })
    }

    pub(crate) fn fail(&self, why: &str) {
        self.failure
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(|| why.to_owned());
    }

    pub(crate) fn failure(&self) -> Option<String> {
        self.failure
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// Whether creating `output` would overwrite the existing file `input`, under the same name or
/// through a link. (Hard links are only recognised on Unix.) Only looks at the file system
/// entries: opening a pipe here would block.
pub fn would_overwrite(input: &Path, output: &Path) -> bool {
    let (Ok(i), Ok(o)) = (std::fs::metadata(input), std::fs::metadata(output)) else {
        return false; // no such input, or an output that does not exist yet
    };
    if !i.is_file() || !o.is_file() {
        return false; // devices and pipes are not truncated
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (i.dev(), i.ino()) == (o.dev(), o.ino()) {
            return true;
        }
    }
    matches!((input.canonicalize(), output.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

impl HackRfDvbt {
    /// Opens the source and starts the threads. `record` writes the raw radio samples (cs8) too.
    pub fn start(
        settings: HackRfSettings,
        source: Source,
        record: Option<PathBuf>,
        ts_sink: TsSink,
    ) -> Result<Self, HackRfError> {
        let tune = settings.tune().map_err(HackRfError::Usb)?;
        if let (Source::File { path, .. }, Some(rec)) = (&source, &record) {
            if would_overwrite(path, rec) {
                return Err(HackRfError::OverwritesInput(rec.display().to_string()));
            }
        }
        let radio_rate = tune.rate_hz as f64 / tune.rate_div as f64;
        let status = Arc::new(Mutex::new(HackRfStatus {
            frequency_mhz: settings.frequency_mhz,
            bandwidth_mhz: settings.bandwidth_mhz,
            radio_rate,
            filter_hz: tune.filter_hz,
            lna_db: tune.lna_db,
            vga_db: tune.vga_db,
            amp: tune.amp,
            ..HackRfStatus::default()
        }));
        let shared = Shared::new(status.clone(), HACKRF);
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = sync_channel::<Vec<u8>>(QUEUED_TRANSFERS);
        let mut threads = Vec::new();
        let mut stream: Option<RxStream> = None;
        let is_f32;
        match &source {
            Source::HackRf => {
                is_f32 = false;
                let mut dev = HackRf::open(
                    Some(&settings.serial)
                        .filter(|s| !s.is_empty())
                        .map(String::as_str),
                )?;
                dev.apply(&tune)?;
                let name = format!("{} {}", board_name(dev.board_id()), dev.serial());
                tracing::info!(
                    "[HackRF] {name} (firmware {}): {:.4} MHz, {:.4} Msps, filter {:.2} MHz, LNA {} VGA {} amp {}",
                    dev.firmware(),
                    tune.freq_hz as f64 / 1e6,
                    radio_rate / 1e6,
                    tune.filter_hz as f64 / 1e6,
                    tune.lna_db,
                    tune.vga_db,
                    tune.amp
                );
                lock(&status).source = name;
                let sh = shared.clone();
                let tx2 = tx.clone();
                stream = Some(dev.start_rx(move |bytes| push(&tx2, &sh, bytes.to_vec()))?);
            }
            Source::File {
                path,
                format,
                realtime,
                repeat,
            } => {
                is_f32 = *format == IqFormat::Cf32;
                let mut f = File::open(path)
                    .map_err(|e| HackRfError::Usb(format!("{}: {e}", path.display())))?;
                lock(&status).source = path.display().to_string();
                let (fmt, rt, rep, p) = (*format, *realtime, *repeat, path.clone());
                let (sh, stop2, tx2) = (shared.clone(), stop.clone(), tx.clone());
                threads.push(
                    std::thread::Builder::new()
                        .name("iq-file".into())
                        .spawn(move || {
                            let sample = if fmt == IqFormat::Cf32 { 8 } else { 2 };
                            let chunk = 262_144usize;
                            let t0 = Instant::now();
                            let mut sent = 0u64;
                            let mut buf = vec![0u8; chunk];
                            while !stop2.load(Ordering::Relaxed) {
                                let n = match read_samples(&mut f, &mut buf, sample) {
                                    Ok(0) if rep => match File::open(&p) {
                                        Ok(nf) => {
                                            f = nf;
                                            continue;
                                        }
                                        Err(e) => {
                                            sh.fail(&format!("cannot read {}: {e}", p.display()));
                                            break;
                                        }
                                    },
                                    Ok(0) => break,
                                    Ok(n) => n,
                                    Err(e) => {
                                        sh.fail(&format!("cannot read {}: {e}", p.display()));
                                        break;
                                    }
                                };
                                let mut v = buf[..n].to_vec();
                                if fmt == IqFormat::Cu8 {
                                    v.iter_mut().for_each(|b| *b ^= 0x80);
                                }
                                sent += n as u64;
                                if rt {
                                    let due = sent as f64 / sample as f64 / radio_rate;
                                    let el = t0.elapsed().as_secs_f64();
                                    if due > el {
                                        std::thread::sleep(Duration::from_secs_f64(due - el));
                                    }
                                    push(&tx2, &sh, v);
                                } else if tx2.send(v).is_err() {
                                    break;
                                }
                            }
                        })
                        .map_err(|e| HackRfError::Usb(e.to_string()))?,
                );
            }
        }
        drop(tx);
        lock(&status).running = true;
        let bw = settings.bandwidth_mhz;
        let offset = settings.tuning_offset_khz * 1e3;
        let (sh, stop2) = (shared.clone(), stop.clone());
        let center_mhz = settings.frequency_mhz + offset / 1e6;
        let analyzer = SpectrumAnalyzer::with_view(
            radio_rate,
            center_mhz,
            settings.frequency_mhz,
            bw,
            settings.view_mhz,
        );
        let (chain, finder) = if settings.atv.is_some() {
            let capture = Capture {
                rate_hz: radio_rate,
                center_mhz,
                filter_hz: tune.filter_hz,
            };
            let atv = AtvChain::new(&settings, &capture).map_err(HackRfError::Usb)?;
            // (the finder knows digital signals only)
            (Chain::Atv(Box::new(atv)), None)
        } else {
            let standard = settings.effective_standard().map_err(HackRfError::Usb)?;
            let fe = Fe::for_radio(bw, settings.decimation(), radio_rate, offset);
            let demods = Demods::new(standard, bw, settings.low_priority, shared.tag);
            let usable = f64::from(tune.filter_hz) / 1e6;
            let mut finder = SignalFinder::sparse(radio_rate, center_mhz, usable);
            let mut chain = Chain::dvb(fe, None, demods);
            if is_very_narrow(bw) {
                finder = finder.near(settings.frequency_mhz);
                let d = settings.decimation();
                chain.set_follow(settings.frequency_mhz, standard, move |at_hz| {
                    Fe::for_radio(bw, d, radio_rate, offset - at_hz)
                });
            }
            (chain, Some(finder))
        };
        threads.push(
            std::thread::Builder::new()
                .name("dvb-dsp".into())
                .spawn(move || {
                    dsp(
                        rx, sh, stop2, stream, chain, is_f32, record, ts_sink, analyzer, finder,
                    )
                })
                .map_err(|e| HackRfError::Usb(e.to_string()))?,
        );
        Ok(Self {
            status,
            shared,
            stop,
            threads,
        })
    }

    /// Finds the bandwidth and standard of the signal on `settings.frequency_mhz` by itself and
    /// decodes it; looks again when it goes away. See [`crate::auto`] for how, and for which settings apply.
    pub fn start_auto(
        settings: HackRfSettings,
        source: Source,
        ts_sink: TsSink,
    ) -> Result<Self, HackRfError> {
        let status = Arc::new(Mutex::new(HackRfStatus::default()));
        let shared = Shared::new(status, HACKRF);
        let input: Box<dyn Input> = match source {
            Source::HackRf => Box::new(RadioInput::open(&settings, shared.clone())?),
            Source::File {
                path,
                format,
                realtime,
                repeat,
            } => Box::new(FileInput::open(&settings, path, format, realtime, repeat)?),
        };
        Self::run_auto(settings, input, shared, ts_sink)
    }

    fn run_auto(
        settings: HackRfSettings,
        input: Box<dyn Input>,
        shared: Arc<Shared>,
        ts_sink: TsSink,
    ) -> Result<Self, HackRfError> {
        let status = shared.status.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let (sh, stop2) = (shared.clone(), stop.clone());
        let mut receiver = AutoReceiver::new(settings, input, sh, stop2, ts_sink);
        receiver.publish(false);
        let thread = std::thread::Builder::new()
            .name("dvb-dsp".into())
            .spawn(move || receiver.run())
            .map_err(|e| HackRfError::Usb(e.to_string()))?;
        Ok(Self {
            status,
            shared,
            stop,
            threads: vec![thread],
        })
    }

    /// [`start_auto`](Self::start_auto) on another radio. Of the settings, the frequency, the
    /// standard and `low_priority` are used; the rest is the input's business. `tag` names the
    /// radio in the log messages.
    pub fn start_auto_input(
        settings: HackRfSettings,
        input: Box<dyn Input>,
        tag: &'static str,
        ts_sink: TsSink,
    ) -> Result<Self, HackRfError> {
        let shared = Shared::new(Arc::default(), tag);
        Self::run_auto(settings, input, shared, ts_sink)
    }

    /// [`start`](Self::start) on another radio, which is already set up for the channel. Of the
    /// settings, the frequency, bandwidth, standard and `low_priority` are used. The DC offset
    /// is taken out of the samples: the radio may be tuned to the middle of the channel.
    pub fn start_input(
        settings: HackRfSettings,
        mut input: Box<dyn Input>,
        tag: &'static str,
        record: Option<PathBuf>,
        ts_sink: TsSink,
    ) -> Result<Self, HackRfError> {
        let bw = settings.bandwidth_mhz;
        let c = input.capture();
        let usable = f64::from(c.filter_hz) / 1e6;
        let (chain, finder) = if settings.atv.is_some() {
            let atv = AtvChain::new(&settings, &c).map_err(HackRfError::Usb)?;
            (Chain::Atv(Box::new(atv)), None)
        } else {
            if !bandwidth_ok(bw) && !(is_very_narrow(bw) && input.very_narrow()) {
                return Err(HackRfError::Usb(format!("no channel is {bw} MHz wide")));
            }
            let standard = settings.effective_standard().map_err(HackRfError::Usb)?;
            let offset_hz = (c.center_mhz - settings.frequency_mhz) * 1e6;
            let fe = Fe::for_capture(bw, c.rate_hz, offset_hz);
            let demods = Demods::new(standard, bw, settings.low_priority, tag);
            let mut finder = SignalFinder::sparse(c.rate_hz, c.center_mhz, usable);
            let mut chain = Chain::dvb(fe, Some(DcBlock::for_channel(c.rate_hz, bw)), demods);
            if is_very_narrow(bw) {
                finder = finder.near(settings.frequency_mhz);
                chain.set_follow(settings.frequency_mhz, standard, move |at_hz| {
                    Fe::for_capture(bw, c.rate_hz, offset_hz - at_hz)
                });
            }
            (chain, Some(finder))
        };
        let status = Arc::new(Mutex::new(HackRfStatus {
            source: input.name(),
            running: true,
            frequency_mhz: settings.frequency_mhz,
            bandwidth_mhz: bw,
            radio_rate: c.rate_hz,
            filter_hz: c.filter_hz,
            ..HackRfStatus::default()
        }));
        let shared = Shared::new(status.clone(), tag);
        let stop = Arc::new(AtomicBool::new(false));
        let is_f32 = input.is_f32();
        // short: the input has a queue of its own
        let (tx, rx) = sync_channel::<Vec<u8>>(4);
        let (sh, stop2) = (shared.clone(), stop.clone());
        let spawn = |name: &str, f: Box<dyn FnOnce() + Send>| {
            std::thread::Builder::new()
                .name(name.into())
                .spawn(f)
                .map_err(|e| HackRfError::Usb(e.to_string()))
        };
        let reader = spawn(
            "iq-input",
            Box::new(move || {
                while !stop2.load(Ordering::Relaxed) {
                    let next = input.next();
                    sh.dropped.store(input.dropped(), Ordering::Relaxed);
                    sh.transfer_errors
                        .store(input.transfer_errors(), Ordering::Relaxed);
                    match next {
                        Ok(Samples::Data(b)) => {
                            if tx.send(b).is_err() {
                                break;
                            }
                        }
                        Ok(Samples::Wait) => {}
                        Ok(Samples::End) => break,
                        Err(e) => {
                            tracing::warn!("[{}] {e}", sh.tag);
                            sh.fail(&e);
                            break;
                        }
                    }
                }
            }),
        )?;
        let analyzer = SpectrumAnalyzer::with_view(
            c.rate_hz,
            c.center_mhz,
            settings.frequency_mhz,
            bw,
            settings.view_mhz,
        );
        let (sh, stop2) = (shared.clone(), stop.clone());
        let dsp_thread = spawn(
            "dvb-dsp",
            Box::new(move || {
                dsp(
                    rx, sh, stop2, None, chain, is_f32, record, ts_sink, analyzer, finder,
                )
            }),
        )?;
        Ok(Self {
            status,
            shared,
            stop,
            threads: vec![reader, dsp_thread],
        })
    }

    /// Latest status (updated about 4 times a second).
    pub fn status(&self) -> HackRfStatus {
        lock(&self.status).clone()
    }

    /// The DSP thread has ended (source gone or file finished).
    pub fn finished(&self) -> bool {
        self.threads.last().is_none_or(|t| t.is_finished())
    }

    /// Stops the threads (and the radio).
    pub fn stop(mut self) {
        self.shutdown();
    }

    /// Like [`stop`](Self::stop), and says whether the run was complete: the error is the first
    /// failure that cost input or output (radio lost, recording not readable or not writable).
    pub fn finish(mut self) -> Result<(), String> {
        self.shutdown();
        self.shared.failure().map_or(Ok(()), Err)
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

impl Drop for HackRfDvbt {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub(crate) fn lock(m: &Mutex<HackRfStatus>) -> std::sync::MutexGuard<'_, HackRfStatus> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn push(tx: &SyncSender<Vec<u8>>, sh: &Shared, v: Vec<u8>) {
    if let Err(TrySendError::Full(_)) = tx.try_send(v) {
        sh.dropped.fetch_add(1, Ordering::Relaxed);
    }
}

/// Reads until `buf` holds whole samples of `size` bytes (its length is a multiple of that): a
/// pipe may hand over any number of bytes. 0 is the end; a part of a sample there is dropped.
pub(crate) fn read_samples(
    f: &mut impl Read,
    buf: &mut [u8],
    size: usize,
) -> std::io::Result<usize> {
    let mut n = 0;
    loop {
        match f.read(&mut buf[n..]) {
            Ok(0) => return Ok(n - n % size),
            Ok(k) => {
                n += k;
                if n.is_multiple_of(size) {
                    return Ok(n);
                }
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

/// Level of the input samples.
#[derive(Default)]
pub(crate) struct LevelMeter {
    power: f64,
    n: u64,
    clipped: u64,
}

impl LevelMeter {
    pub(crate) fn add_i8(&mut self, iq: &[i8]) {
        for &v in iq.iter().step_by(7) {
            let a = v as i32;
            self.power += (a * a) as f64;
            self.n += 1;
            if !(-127..=126).contains(&a) {
                self.clipped += 1;
            }
        }
    }

    pub(crate) fn add_f32(&mut self, x: &[datv_dvbt::Complex32]) {
        for v in x.iter().flat_map(|v| [v.re, v.im]).step_by(7) {
            // a NaN or infinity would stay in the sum
            if v.is_finite() {
                self.power += f64::from(v * 128.0).powi(2);
                self.n += 1;
                if !(-127..=126).contains(&to_i8(v)) {
                    self.clipped += 1;
                }
            }
        }
    }

    /// The level since the last call.
    pub(crate) fn publish(&mut self, s: &mut HackRfStatus) {
        if self.n > 0 {
            // a full-scale sine has mean square 127^2 / 2 per component
            s.input_dbfs = 10.0
                * (self.power / self.n as f64 / (127.0 * 127.0 / 2.0))
                    .max(1e-12)
                    .log10();
            s.clip_fraction = self.clipped as f64 / self.n as f64;
        }
        *self = Self::default();
    }
}

/// The samples of a cf32 buffer.
pub(crate) fn cf32(b: &[u8], out: &mut Vec<datv_dvbt::Complex32>) {
    out.clear();
    out.extend(b.chunks_exact(8).map(|c| {
        let re = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
        let im = f32::from_le_bytes([c[4], c[5], c[6], c[7]]);
        datv_dvbt::Complex32::new(re, im)
    }));
}

/// The samples of a cs8 buffer.
pub(crate) fn i8_samples(iq: &[i8], out: &mut Vec<datv_dvbt::Complex32>) {
    out.clear();
    out.extend(
        iq.chunks_exact(2)
            .map(|p| datv_dvbt::Complex32::new(f32::from(p[0]) / 128.0, f32::from(p[1]) / 128.0)),
    );
}

#[allow(clippy::too_many_arguments)]
fn dsp(
    rx: Receiver<Vec<u8>>,
    sh: Arc<Shared>,
    stop: Arc<AtomicBool>,
    stream: Option<RxStream>,
    mut chain: Chain,
    is_f32: bool,
    record: Option<PathBuf>,
    mut ts_sink: TsSink,
    mut analyzer: SpectrumAnalyzer,
    mut finder: Option<SignalFinder>,
) {
    let mut rec = record.and_then(|p| match File::create(&p) {
        Ok(f) => Some(BufWriter::new(f)),
        Err(e) => {
            let why = format!("cannot record to {}: {e}", p.display());
            tracing::warn!("[{}] {why}", sh.tag);
            sh.fail(&why);
            None
        }
    });
    let mut pkts = Vec::new();
    let mut f32buf = Vec::new();
    let mut level = LevelMeter::default();
    let mut signals = None;
    let mut last_pub = Instant::now();
    let mut meter = RateMeter::new(chain.rate_hold_sec(), Instant::now());
    let mut error = String::new();
    let mut done = false;
    let mut lost = false;
    loop {
        if stop.load(Ordering::Relaxed) {
            // what FM-ATV still has in work belongs to the stream: a picture must not end halfway
            chain.finish(&mut pkts);
            if !pkts.is_empty() {
                ts_sink(&pkts);
                chain.fill_status(&mut lock(&sh.status));
            }
            break;
        }
        let buf = match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(b) => Some(b),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                // the file ended or the radio is gone: publish the final status, then stop
                done = true;
                if let (None, Some(e)) = (&stream, sh.failure()) {
                    error = e;
                }
                None
            }
        };
        if let Some(b) = buf {
            if is_f32 {
                cf32(&b, &mut f32buf);
            }
            if rec.is_some() {
                // a recording must be continuous: it ends at the first transfer the DSP queue
                // drops, also one dropped before this thread was ready
                let dropped = sh.dropped.load(Ordering::Relaxed);
                // the samples of a failed transfer are missing too (counted here for an `Input`)
                let failed = sh.transfer_errors.load(Ordering::Relaxed);
                if dropped > 0 {
                    if let Some(w) = rec.take() {
                        finish_recording(w, &sh);
                    }
                    error = format!(
                        "recording stopped: {dropped} transfer(s) of samples were lost because the PC \
                         or its connection to the radio fell behind; the file is continuous up \
                         to that point"
                    );
                    tracing::warn!("[{}] {error}", sh.tag);
                    sh.fail(&error);
                } else if failed > 0 {
                    if let Some(w) = rec.take() {
                        finish_recording(w, &sh);
                    }
                    error = format!(
                        "recording stopped: {failed} USB transfer(s) failed; the file is \
                         continuous up to that point"
                    );
                    tracing::warn!("[{}] {error}", sh.tag);
                    sh.fail(&error);
                } else if let Some(w) = rec.as_mut() {
                    let written = if is_f32 {
                        let cs8: Vec<u8> = f32buf
                            .iter()
                            .flat_map(|v| [to_i8(v.re) as u8, to_i8(v.im) as u8])
                            .collect();
                        w.write_all(&cs8)
                    } else {
                        w.write_all(&b)
                    };
                    if let Err(e) = written {
                        error = format!("recording stopped: the file could not be written: {e}");
                        tracing::warn!("[{}] {error}", sh.tag);
                        sh.fail(&error);
                        rec = None;
                    }
                }
            }
            if is_f32 {
                level.add_f32(&f32buf);
                analyzer.feed_f32(&f32buf);
                if let Some(f) = finder.as_mut() {
                    if let Some(found) = f.feed_f32(&f32buf) {
                        chain.follow(&found);
                        signals = Some(found);
                    }
                }
                chain.feed_f32(&mut f32buf, &mut pkts);
            } else {
                let iq: Vec<i8> = b.iter().map(|&x| x as i8).collect();
                level.add_i8(&iq);
                analyzer.feed_i8(&iq);
                if let Some(f) = finder.as_mut() {
                    if let Some(found) = f.feed_i8(&iq) {
                        chain.follow(&found);
                        signals = Some(found);
                    }
                }
                chain.feed_i8(&iq, &mut f32buf, &mut pkts);
            }
        }
        if done {
            chain.finish(&mut pkts);
        }
        if !pkts.is_empty() {
            ts_sink(&pkts);
            meter.bytes += pkts.len() as u64;
            pkts.clear();
        }
        if let Some(s) = &stream {
            if (s.lost() || done) && !lost {
                lost = true;
                error = "the HackRF stopped sending samples (unplugged?)".into();
                tracing::warn!("[{}] {error}", sh.tag);
                sh.fail(&error);
            }
        }
        if done || last_pub.elapsed() >= Duration::from_millis(250) {
            last_pub = Instant::now();
            let mut s = lock(&sh.status);
            level.publish(&mut s);
            if let Some(sp) = analyzer.take() {
                s.spectrum = Some(sp);
            }
            if done {
                signals = finder.as_mut().and_then(SignalFinder::finish).or(signals);
            }
            if let Some(found) = signals.take() {
                s.signals = found;
            }
            s.dropped_transfers = sh.dropped.load(Ordering::Relaxed);
            s.transfer_errors = stream.as_ref().map_or_else(
                || sh.transfer_errors.load(Ordering::Relaxed),
                RxStream::transfer_errors,
            );
            chain.fill_status(&mut s);
            if let Some(mbps) = meter.take(Instant::now()) {
                s.ts_mbps = mbps;
            }
            s.error.clone_from(&error);
            s.running = stream.as_ref().is_none_or(|x| !x.lost());
        }
        if done {
            break;
        }
    }
    if let Some(w) = rec {
        finish_recording(w, &sh);
    }
    lock(&sh.status).running = false;
    drop(stream);
}

/// What turns the radio's samples into transport packets.
enum Chain {
    Dvb(Box<DvbChain>),
    Atv(Box<AtvChain>),
}

/// Analogue television, with a buffer for its samples.
pub(crate) struct AtvChain {
    rx: AtvReceiver,
    dc: Option<DcBlock>,
    iq: Vec<(f32, f32)>,
}

impl AtvChain {
    /// `s.atv` has to say which kind.
    pub(crate) fn new(s: &HackRfSettings, c: &Capture) -> Result<Self, String> {
        let atv = s.atv.unwrap_or_default();
        let mode = atv.mode.ok_or("FM or AM? Only --auto finds out")?;
        atv.check(mode, s.bandwidth_mhz)?;
        let offset_hz = (c.center_mhz - s.frequency_mhz) * 1e6;
        let usable_hz = f64::from(c.filter_hz).min(0.95 * c.rate_hz);
        let room = (usable_hz - 2.0 * offset_hz.abs()) / 1e6;
        if mode == AtvMode::Fm && room < *datv_atv::WIDTH_MHZ.start() {
            return Err(format!(
                "FM-ATV does not fit in {:.1} Msps",
                c.rate_hz / 1e6
            ));
        }
        let rx = AtvReceiver::new(AtvSettings {
            mode,
            rate_hz: c.rate_hz,
            usable_hz,
            width_mhz: s.bandwidth_mhz.min(room),
            offset_hz,
            sound: atv.sound,
            video_kbps: atv.video_kbps,
        })
        .map_err(|e| e.to_string())?;
        // On FM the receiver measures the DC offset itself. On AM it is a line in the picture,
        // unless the carrier is there.
        let dc = (mode == AtvMode::Am && offset_hz.abs() > 200e3).then(|| DcBlock::new(c.rate_hz));
        Ok(Self {
            rx,
            dc,
            iq: Vec::new(),
        })
    }

    /// Takes samples (and may change them), appends packets to `out`.
    pub(crate) fn feed(&mut self, x: &mut [datv_dvbt::Complex32], out: &mut Vec<u8>) {
        if let Some(dc) = self.dc.as_mut() {
            dc.process(x);
        }
        self.iq.clear();
        self.iq.extend(x.iter().map(|v| (v.re, v.im)));
        self.rx.feed(&self.iq, out);
    }

    pub(crate) fn finish(&mut self, out: &mut Vec<u8>) {
        self.rx.finish(out);
    }

    pub(crate) fn locked(&self) -> bool {
        self.rx.status().locked
    }

    pub(crate) fn fill_status(&self, s: &mut HackRfStatus) {
        let st = self.rx.status();
        let v = st.video;
        s.standard = if st.locked {
            self.rx.mode().name()
        } else {
            "searching"
        }
        .into();
        s.ts_locked = st.locked;
        s.tps = if st.locked {
            st.describe()
        } else {
            String::new()
        };
        s.snr_db = v.snr_db;
        s.cfo_hz = v.centre_mhz * 1e6;
        s.ok_packets = st.packets;
        s.reacquisitions = v.locks.saturating_sub(1);
        s.hardware = Some(Hardware {
            atv: AtvFields {
                deviation_mhz: v.deviation_mhz,
                inverted: v.inverted,
                colour: v.colour,
                sound_mhz: st.sound_mhz,
                sound_deviation_khz: st.sound_deviation_khz,
                filter_mhz: st.width_mhz,
            },
        });
    }
}

/// DVB-T and DVB-T2: front end, DC removal where the radio needs it, demodulators, and the
/// samples between them.
struct DvbChain {
    fe: Fe,
    dc: Option<DcBlock>,
    demods: Demods,
    nat: Vec<datv_dvbt::Complex32>,
    /// For the very narrow channels.
    follow: Option<Follow>,
}

/// Moves a front end to where the signal is.
struct Follow {
    frequency_mhz: f64,
    standard: Standard,
    /// Makes one for a signal so many Hz above that frequency.
    front_end: Box<dyn Fn(f64) -> Fe + Send>,
    /// Where it is now, from the frequency asked for.
    at_hz: f64,
    /// Where the signal was in the result before.
    before: Option<f64>,
}

/// The demodulators lock within 8 % of the width; the front end is moved when the signal is
/// farther from its middle than this share.
const FOLLOW_SHARE: f64 = 0.04;

impl DvbChain {
    /// While nothing is locked: to the signal seen in two results in a row, when it is too far off
    /// to lock.
    fn follow(&mut self, found: &[Signal]) {
        let Some(f) = self.follow.as_mut() else {
            return;
        };
        let bw = exact_bw_mhz(self.demods.bw);
        let near = FOLLOW_SHARE * bw * 1e6;
        let seen = found
            .iter()
            .filter(|s| s.candidates.iter().any(|c| c.bandwidth_mhz == bw))
            .filter(|s| on_frequency(s, f.frequency_mhz))
            .map(|s| (s.centre_mhz - f.frequency_mhz) * 1e6)
            // (there may be several: the nearest)
            .min_by(|a, b| a.abs().total_cmp(&b.abs()));
        let before = std::mem::replace(&mut f.before, seen);
        let (Some(now), Some(before)) = (seen, before) else {
            return;
        };
        if self.demods.locked() || (now - before).abs() > near || (now - f.at_hz).abs() <= near {
            return;
        }
        tracing::info!("[{}] signal {now:.0} Hz off", self.demods.tag);
        f.at_hz = now;
        self.fe = (f.front_end)(now);
        self.demods =
            Demods::new(f.standard, self.demods.bw, self.demods.lp, self.demods.tag).centred(now);
    }
}

impl Chain {
    fn dvb(fe: Fe, dc: Option<DcBlock>, demods: Demods) -> Self {
        Chain::Dvb(Box::new(DvbChain {
            fe,
            dc,
            demods,
            nat: Vec::new(),
            follow: None,
        }))
    }

    /// Keeps the front end on the signal nearest to `frequency_mhz`.
    fn set_follow(
        &mut self,
        frequency_mhz: f64,
        standard: Standard,
        front_end: impl Fn(f64) -> Fe + Send + 'static,
    ) {
        if let Chain::Dvb(d) = self {
            d.follow = Some(Follow {
                frequency_mhz,
                standard,
                front_end: Box::new(front_end),
                at_hz: 0.0,
                before: None,
            });
        }
    }

    /// The signals found in the radio's samples.
    fn follow(&mut self, found: &[Signal]) {
        if let Chain::Dvb(d) = self {
            d.follow(found);
        }
    }

    /// How long without packets the bit rate shown stays as it was.
    fn rate_hold_sec(&self) -> f64 {
        match self {
            Chain::Dvb(d) => rate_hold_sec(native_rate(d.demods.bw)),
            Chain::Atv(..) => 1.0,
        }
    }

    /// Takes samples (and may change them), appends packets to `out`.
    fn feed_f32(&mut self, x: &mut [datv_dvbt::Complex32], out: &mut Vec<u8>) {
        match self {
            Chain::Dvb(d) => {
                if let Some(dc) = d.dc.as_mut() {
                    dc.process(x);
                }
                d.nat.clear();
                d.fe.process(x, &mut d.nat);
                d.demods.feed(&d.nat);
                d.demods.take_packets(out);
            }
            Chain::Atv(a) => a.feed(x, out),
        }
    }

    /// The same for the HackRF's samples; `scratch` is room for them as floats.
    fn feed_i8(&mut self, x: &[i8], scratch: &mut Vec<datv_dvbt::Complex32>, out: &mut Vec<u8>) {
        match self {
            Chain::Dvb(d) if d.dc.is_none() => {
                d.nat.clear();
                d.fe.process_i8(x, &mut d.nat);
                d.demods.feed(&d.nat);
                d.demods.take_packets(out);
            }
            _ => {
                i8_samples(x, scratch);
                self.feed_f32(scratch, out);
            }
        }
    }

    /// The input has ended, or the receiver is being stopped. (DVB has nothing left to give.)
    fn finish(&mut self, out: &mut Vec<u8>) {
        if let Chain::Atv(a) = self {
            a.finish(out);
        }
    }

    fn fill_status(&self, s: &mut HackRfStatus) {
        match self {
            Chain::Dvb(d) => d.demods.fill_status(s),
            Chain::Atv(a) => a.fill_status(s),
        }
    }
}

/// A float sample (1.0 = full scale) as the signed 8-bit value the front ends scale to it.
fn to_i8(v: f32) -> i8 {
    (v * 128.0).round() as i8 // saturates
}

fn finish_recording(mut w: BufWriter<File>, sh: &Shared) {
    if let Err(e) = w.flush() {
        let why = format!("the recording could not be written: {e}");
        tracing::warn!("[{}] {why}", sh.tag);
        sh.fail(&why);
    }
}

/// The front end of either standard.
pub(crate) enum Fe {
    T(FrontEnd),
    T2(T2FrontEnd),
}

impl Fe {
    /// For a HackRF set up as [`HackRfSettings::tune`] says.
    fn for_radio(bw: f64, decimation: usize, radio_rate: f64, offset_hz: f64) -> Self {
        if is_1_7(bw) {
            Fe::T2(T2FrontEnd::new(
                radio_rate,
                datv_dvbt2::native_rate_hz(bw),
                half_occupied_hz(bw),
                offset_hz,
            ))
        } else {
            Fe::T(FrontEnd::new(bw, decimation, offset_hz))
        }
    }

    /// For the channel `offset_hz` below the middle of a capture of any rate: decimation when
    /// the channel's native rate divides the capture's, a resampler otherwise.
    pub(crate) fn for_capture(bw: f64, rate: f64, offset_hz: f64) -> Self {
        let d = rate / native_rate_hz(bw);
        if !is_1_7(bw) && (d - d.round()).abs() < 1e-6 * d {
            return Fe::T(FrontEnd::new(bw, d.round() as usize, offset_hz));
        }
        Fe::T2(T2FrontEnd::new(
            rate,
            native_rate(bw),
            half_occupied_hz(bw),
            offset_hz,
        ))
    }

    pub(crate) fn process(
        &mut self,
        x: &[datv_dvbt::Complex32],
        out: &mut Vec<datv_dvbt::Complex32>,
    ) {
        match self {
            Fe::T(f) => f.process(x, out),
            Fe::T2(f) => f.process(x, out),
        }
    }
    fn process_i8(&mut self, iq: &[i8], out: &mut Vec<datv_dvbt::Complex32>) {
        match self {
            Fe::T(f) => f.process_i8(iq, out),
            Fe::T2(f) => f.process_i8(iq, out),
        }
    }
}

/// OFDM sample rate of a channel, for either standard.
pub(crate) fn native_rate(bw: f64) -> f64 {
    datv_dvbt2::native_rate_hz(exact_bw_mhz(bw))
}

/// Seconds without lock after which `Auto` searches for both standards again.
const AUTO_RELEASE_SEC: f64 = 5.0;

/// The longest DVB-T2 frame the firmware makes, in samples at the native rate: 250 ms at
/// 250 kHz, and as many samples in every other channel (1 s at 62.5 kHz).
pub(crate) const LONGEST_T2_FRAME: f64 = 0.25 * 0.25 * 8e6 / 7.0;

/// How long `Auto` keeps a receiver without lock, in samples: `AUTO_RELEASE_SEC`, but at least
/// five of the longest frames.
pub(crate) fn release_after(native: f64) -> u64 {
    (AUTO_RELEASE_SEC * native).max(5.0 * LONGEST_T2_FRAME) as u64
}

/// How long without packets the bit rate shown stays as it was: DVB-T2 packets come a frame at
/// a time, and a frame lasts up to a second in the narrowest channel.
pub(crate) fn rate_hold_sec(native: f64) -> f64 {
    (2.5 * LONGEST_T2_FRAME / native).max(1.0)
}

/// Measures the bitrate of the transport stream for the status.
pub(crate) struct RateMeter {
    hold: f64,
    since: Instant,
    pub(crate) bytes: u64,
}

impl RateMeter {
    pub(crate) fn new(hold: f64, now: Instant) -> Self {
        Self {
            hold,
            since: now,
            bytes: 0,
        }
    }

    /// The new rate in Mbit/s, or `None` while the last one stands: for a second, or without
    /// any packets until the hold time is over.
    pub(crate) fn take(&mut self, now: Instant) -> Option<f64> {
        let el = now.duration_since(self.since).as_secs_f64();
        if el < 1.0 || (self.bytes == 0 && el < self.hold) {
            return None;
        }
        let mbps = self.bytes as f64 * 8.0 / el / 1e6;
        *self = Self::new(self.hold, now);
        Some(mbps)
    }
}

/// The demodulators that run: one, or both while `Auto` searches.
pub(crate) struct Demods {
    /// The radio's name in the log messages.
    tag: &'static str,
    auto: bool,
    bw: f64,
    lp: bool,
    t: Option<DvbtReceiver>,
    t2: Option<Dvbt2Receiver>,
    /// Samples (at the native rate) since the receiver kept by `Auto` last had lock: counted
    /// in samples, not wall time, so a recording replayed at full speed decides the same.
    since_lock: u64,
    /// [`release_after`] in samples.
    release_after: u64,
    /// How far the middle of the samples is from the frequency asked for: part of the offset
    /// reported.
    centre_hz: f64,
}

impl Demods {
    pub(crate) fn new(standard: Standard, bw: f64, lp: bool, tag: &'static str) -> Self {
        let mk_t = || {
            let mut d = DvbtReceiver::new(bw);
            d.set_low_priority(lp);
            d
        };
        let (t, t2) = match standard {
            Standard::Auto => (Some(mk_t()), Some(Dvbt2Receiver::new(exact_bw_mhz(bw)))),
            Standard::DvbT => (Some(mk_t()), None),
            Standard::DvbT2 => (None, Some(Dvbt2Receiver::new(exact_bw_mhz(bw)))),
        };
        Self {
            tag,
            auto: standard == Standard::Auto,
            bw,
            lp,
            t,
            t2,
            since_lock: 0,
            release_after: release_after(datv_dvbt2::native_rate_hz(exact_bw_mhz(bw))),
            centre_hz: 0.0,
        }
    }

    /// For samples whose middle is `hz` above the frequency asked for.
    pub(crate) fn centred(mut self, hz: f64) -> Self {
        self.centre_hz = hz;
        self
    }

    fn t_locked(d: &DvbtReceiver) -> bool {
        let st = d.status();
        st.state == 2 && st.detect >= 3
    }

    fn t2_locked(d: &Dvbt2Receiver) -> bool {
        d.status().ts_flowing()
    }

    /// A transport stream is coming out.
    pub(crate) fn locked(&self) -> bool {
        self.t.as_ref().is_some_and(Self::t_locked) || self.t2.as_ref().is_some_and(Self::t2_locked)
    }

    /// How far off its frequency the locked signal is; 0 without lock.
    pub(crate) fn cfo_hz(&self) -> f64 {
        let t = self.t.as_ref().filter(|d| Self::t_locked(d));
        let t2 = self.t2.as_ref().filter(|d| Self::t2_locked(d));
        t2.map(|d| d.status().cfo_hz)
            .or(t.map(|d| d.status().cfo_hz))
            .map_or(0.0, |hz| hz + self.centre_hz)
    }

    /// A DVB-T signal in the 8K or 4K mode is there, locked or not.
    pub(crate) fn sees_long_symbols(&self) -> bool {
        self.t.as_ref().is_some_and(|d| {
            let st = d.status();
            st.detect >= 1 && st.mode.is_some_and(|m| m != MODE_2K)
        })
    }

    pub(crate) fn feed(&mut self, x: &[datv_dvbt::Complex32]) {
        if let Some(d) = self.t.as_mut() {
            d.feed(x);
        }
        if let Some(d) = self.t2.as_mut() {
            d.feed(x);
        }
        if !self.auto {
            return;
        }
        self.since_lock += x.len() as u64;
        match (&self.t, &self.t2) {
            (Some(t), Some(t2)) => {
                // searching: keep the first that locks
                if Self::t2_locked(t2) {
                    tracing::info!(
                        "[{}] DVB-T2 signal: {}",
                        self.tag,
                        t2.status().cfg.map(|c| c.describe()).unwrap_or_default()
                    );
                    self.t = None;
                    self.since_lock = 0;
                } else if Self::t_locked(t) {
                    tracing::info!("[{}] DVB-T signal", self.tag);
                    self.t2 = None;
                    self.since_lock = 0;
                }
            }
            (t, t2) => {
                let locked = t.as_ref().is_some_and(Self::t_locked)
                    || t2.as_ref().is_some_and(Self::t2_locked);
                if locked {
                    self.since_lock = 0;
                } else if self.since_lock > self.release_after {
                    tracing::info!("[{}] lock lost: searching for DVB-T and DVB-T2", self.tag);
                    *self = Self::new(Standard::Auto, self.bw, self.lp, self.tag)
                        .centred(self.centre_hz);
                }
            }
        }
    }

    pub(crate) fn take_packets(&mut self, out: &mut Vec<u8>) {
        if let Some(d) = self.t.as_mut() {
            d.take_packets(out);
        }
        if let Some(d) = self.t2.as_mut() {
            d.take_packets(out);
        }
    }

    pub(crate) fn fill_status(&self, s: &mut HackRfStatus) {
        let searching = self.t.is_some() && self.t2.is_some();
        // while both search, show DVB-T once it has seen a DVB-T-like signal and DVB-T2 has not
        let show_t2 = match (&self.t, &self.t2) {
            (_, None) => false,
            (None, Some(_)) => true,
            (Some(t), Some(t2)) => !(t.status().detect >= 1 && t2.status().state == 0),
        };
        if let (true, Some(d)) = (show_t2, self.t2.as_ref()) {
            let mut st = d.status();
            st.cfo_hz += self.centre_hz;
            s.standard = if searching {
                "searching".into()
            } else {
                "DVB-T2".into()
            };
            s.ts_locked = st.ts_flowing();
            s.tps = st.cfg.as_ref().map(|c| c.describe()).unwrap_or_default();
            s.snr_db = st.snr_db;
            s.cfo_hz = st.cfo_hz;
            s.clock_ppm = 0.0;
            s.ok_packets = st.packets_out;
            // packets lost in blocks that did not decode, and packets with a bad CRC
            s.bad_packets = st.lost_packets + st.crc_errors;
            s.reacquisitions = st.reacquisitions;
            s.dvbt2 = Some(st);
        } else if let Some(d) = self.t.as_ref() {
            let mut st = d.status();
            st.cfo_hz += self.centre_hz;
            s.standard = if searching {
                "searching".into()
            } else {
                "DVB-T".into()
            };
            s.ts_locked = st.state == 2 && st.detect >= 3;
            s.tps = st.params.map(|p| p.describe()).unwrap_or_default();
            s.snr_db = st.snr_db;
            s.cfo_hz = st.cfo_hz;
            s.clock_ppm = st.clock_ppm;
            s.ok_packets = st.fec.rs_clean + st.fec.rs_corrected;
            s.bad_packets = st.fec.rs_failed;
            s.reacquisitions = st.reacquisitions;
            s.dvbt = st;
            s.dvbt2 = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The published rate at every status, 250 ms apart, with `burst` bytes before the statuses
    /// numbered in `at`.
    fn rates(bw: f64, burst: u64, at: &[u32], statuses: u32) -> Vec<f64> {
        let t0 = Instant::now();
        let mut m = RateMeter::new(rate_hold_sec(native_rate_hz(bw)), t0);
        let mut shown = 0.0;
        (1..=statuses)
            .map(|k| {
                if at.contains(&k) {
                    m.bytes += burst;
                }
                if let Some(r) = m.take(t0 + Duration::from_millis(250) * k) {
                    shown = r;
                }
                shown
            })
            .collect()
    }

    #[test]
    fn bitrate_between_long_frames() {
        // 62.5 kHz: the packets of a DVB-T2 frame come at once, about 1 s apart
        let r = rates(0.0625, 4136, &[4, 8, 12, 16], 36);
        assert!(r[..3].iter().all(|&v| v == 0.0), "{r:?}");
        // no zero between the frames, nor for the hold time (2.5 s) after the last one
        for (k, v) in r.iter().enumerate().take(25).skip(3) {
            assert!((0.030..0.036).contains(v), "status {}: {v}", k + 1);
        }
        assert!(r[26..].iter().all(|&v| v == 0.0), "{r:?}");
    }

    #[test]
    fn bitrate_of_wide_channels() {
        // 2 MHz: a new rate every second, and 0 a second after the last packet
        let r = rates(2.0, 31_250, &[1, 2, 3, 4, 5, 6, 7, 8], 16);
        assert!(r[..3].iter().all(|&v| v == 0.0), "{r:?}");
        assert!(r[3..11].iter().all(|&v| v == 1.0), "{r:?}");
        assert!(r[11..].iter().all(|&v| v == 0.0), "{r:?}");
    }

    #[test]
    fn explicit_decimation() {
        let s = HackRfSettings::default();
        // the settings file is unchanged when no decimation is set
        let json = serde_json::to_string(&s).expect("json");
        assert!(!json.contains("Decimation"), "{json}");
        let back: HackRfSettings = serde_json::from_str(&json).expect("parse");
        assert_eq!(back.decimation, None);
        assert_eq!(s.decimation(), 4);

        let six = HackRfSettings {
            decimation: Some(6),
            ..HackRfSettings::default()
        };
        assert_eq!(six.decimation(), 6);
        let t = six.tune().expect("tune");
        assert_eq!((t.rate_hz, t.rate_div), (96_000_000, 7));
        let round: HackRfSettings =
            serde_json::from_str(&serde_json::to_string(&six).expect("json")).expect("parse");
        assert_eq!(round, six);

        // 0; above 20 Msps; too slow for the channel 1750 kHz off the radio
        for bad in [0, 9, 1] {
            let s = HackRfSettings {
                decimation: Some(bad),
                ..HackRfSettings::default()
            };
            assert!(s.tune().is_err(), "decimation {bad}");
        }
        // 1.7 MHz runs at 8 Msps whatever the decimation
        let s = HackRfSettings {
            bandwidth_mhz: 1.7,
            decimation: Some(11),
            ..HackRfSettings::default()
        };
        assert_eq!(s.tune().expect("1.7 MHz").rate_hz, 8_000_000);
    }

    #[test]
    fn fm_atv_tuning() {
        let at = |width: f64, offset: f64| HackRfSettings {
            frequency_mhz: 1255.0,
            bandwidth_mhz: width,
            tuning_offset_khz: offset,
            atv: Some(AtvOptions {
                mode: Some(AtvMode::Fm),
                ..AtvOptions::default()
            }),
            ..HackRfSettings::default()
        };
        for (width, offset, filter) in [
            (17.0, 0.0, 20_000_000),
            (10.0, 0.0, 10_000_000),
            (5.0, 1000.0, 7_000_000),
        ] {
            let t = at(width, offset).tune().expect("tune");
            assert_eq!(
                (t.rate_hz, t.rate_div, t.filter_hz),
                (20_000_000, 1, filter)
            );
            assert_eq!(t.freq_hz, 1_255_000_000 + offset as u64 * 1000);
        }
        for (width, offset) in [(2.0, 0.0), (20.0, 0.0), (17.0, 1750.0), (f64::NAN, 0.0)] {
            assert!(at(width, offset).tune().is_err(), "{width} {offset}");
        }
        assert!(at(10.0, f64::NAN).tune().is_err());
        let mut s = at(17.0, 0.0);
        s.atv = Some(AtvOptions {
            mode: Some(AtvMode::Fm),
            video_kbps: 20_000,
            ..AtvOptions::default()
        });
        assert!(s.tune().is_err());
        // AM as it is found: the DC spike beyond the cut sideband, the sound inside the filter
        let s = crate::auto::atv_settings(&s, AtvMode::Am);
        assert!(s.tune().is_err()); // the bit rate
        let s = crate::auto::atv_settings(&HackRfSettings::default(), AtvMode::Am);
        let t = s.tune().expect("tune");
        assert_eq!((t.freq_hz, t.rate_hz), (433_500_000, 20_000_000));
        assert!(t.filter_hz >= 2 * 8_450_000);
        // not in the settings file
        assert!(!serde_json::to_string(&s).expect("json").contains("tv"));
    }

    #[test]
    fn narrow_channels() {
        let at = |bw: f64| HackRfSettings {
            bandwidth_mhz: bw,
            ..HackRfSettings::default()
        };
        // one radio rate for all of them: 64 MHz / 7 = 9.143 Msps
        for (bw, d) in [
            (0.0625, 128),
            (0.125, 64),
            (0.25, 32),
            (0.333, 24),
            (0.5, 16),
            (0.667, 12),
            (0.05, 160),
            (0.03125, 256),
            (0.025, 320),
            (0.005, 1600),
            (0.0125, 640),
        ] {
            let s = at(bw);
            assert_eq!(s.decimation(), d, "{bw}");
            let t = s.tune().expect("tune");
            assert_eq!((t.rate_hz, t.rate_div), (64_000_000, 7), "{bw}");
            assert_eq!(s.effective_standard(), Ok(Standard::Auto));
        }
        // a T2 frame lasts up to 1 s at 62.5 kHz: the times follow it, and only there
        assert_eq!(rate_hold_sec(native_rate_hz(2.0)), 1.0);
        assert!((2.4..2.6).contains(&rate_hold_sec(native_rate_hz(0.0625))));
        assert_eq!(release_after(native_rate_hz(2.0)), 11_428_571);
        assert!(release_after(native_rate_hz(0.0625)) as f64 / native_rate_hz(0.0625) > 4.99);
        // the firmware sends DVB-T2 in them too
        let t2 = HackRfSettings {
            standard: Standard::DvbT2,
            ..at(0.125)
        };
        assert!(t2.tune().is_ok());
        assert_eq!(t2.effective_standard(), Ok(Standard::DvbT2));
        // 1/3 MHz needs a decimation that is a multiple of 3 for an exact rate
        let odd = HackRfSettings {
            decimation: Some(8),
            ..at(0.333)
        };
        assert!(odd.tune().is_err());
        let six = HackRfSettings {
            decimation: Some(6),
            tuning_offset_khz: 500.0,
            ..at(0.333)
        };
        assert_eq!(six.tune().expect("tune").rate_hz, 16_000_000);
        // other widths below 1 MHz are not channels, nor are those of older firmware
        for bad in [0.032, 0.064, 0.128, 0.256, 0.1, 0.8, 0.0, -2.0] {
            assert!(at(bad).tune().is_err(), "{bad}");
        }
    }

    /// Hands out its data in pieces of the given sizes, like a pipe.
    struct Pieces(Vec<u8>, Vec<usize>);

    impl Read for Pieces {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let size = if self.1.is_empty() {
                1
            } else {
                self.1.remove(0)
            };
            let n = size.min(buf.len()).min(self.0.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0.drain(..n);
            Ok(n)
        }
    }

    #[test]
    fn short_reads_keep_the_samples_whole() {
        let data: Vec<u8> = (0..83).collect();
        for size in [2, 8] {
            let mut f = Pieces(data.clone(), vec![3, 1, 5, 16, 7, 2, 30]);
            let (mut buf, mut got) = ([0u8; 16], Vec::new());
            loop {
                let n = read_samples(&mut f, &mut buf, size).expect("read");
                assert!(n.is_multiple_of(size), "{n}");
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
            }
            // everything but the incomplete sample at the end
            assert_eq!(got, data[..83 - 83 % size]);
        }
    }

    /// A receiver whose DSP thread reads `rx`; `dropped` transfers were lost before it started.
    fn receiver(
        rx: Receiver<Vec<u8>>,
        stream: Option<RxStream>,
        record: Option<PathBuf>,
        dropped: u64,
    ) -> HackRfDvbt {
        let status = Arc::new(Mutex::new(HackRfStatus::default()));
        let shared = Arc::new(Shared {
            status: status.clone(),
            dropped: AtomicU64::new(dropped),
            transfer_errors: AtomicU64::new(0),
            tag: HACKRF,
            failure: Mutex::new(None),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let (sh, stop2) = (shared.clone(), stop.clone());
        let s = HackRfSettings::default();
        let rate = 64e6 / 7.0;
        let dsp_thread = std::thread::spawn(move || {
            dsp(
                rx,
                sh,
                stop2,
                stream,
                Chain::dvb(
                    Fe::for_radio(
                        s.bandwidth_mhz,
                        s.decimation(),
                        rate,
                        s.tuning_offset_khz * 1e3,
                    ),
                    None,
                    Demods::new(Standard::DvbT, s.bandwidth_mhz, false, HACKRF),
                ),
                false,
                record,
                Box::new(|_| {}),
                SpectrumAnalyzer::new(rate, 437.0, 435.25, 2.0),
                Some(SignalFinder::sparse(rate, 437.0, 6.0)),
            )
        });
        HackRfDvbt {
            status,
            shared,
            stop,
            threads: vec![dsp_thread],
        }
    }

    /// Stopping FM-ATV in the middle sends what was received until then, to the last packet.
    #[test]
    fn stopping_fm_atv_completes_the_stream() {
        let cs8 = datv_atv::gen::TestSignal::new(datv_atv::System::Ntsc).cs8(0.3);
        let new = || {
            let s = HackRfSettings {
                bandwidth_mhz: 17.0,
                tuning_offset_khz: 0.0,
                atv: Some(AtvOptions {
                    mode: Some(AtvMode::Fm),
                    ..AtvOptions::default()
                }),
                ..HackRfSettings::default()
            };
            let c = Capture::new(&s, &s.tune().expect("fits"));
            AtvChain::new(&s, &c).expect("threads")
        };
        let mut chain = Chain::Atv(Box::new(new()));
        let (mut want, mut scratch) = (Vec::new(), Vec::new());
        for b in cs8.chunks(262_144) {
            let iq: Vec<i8> = b.iter().map(|&x| x as i8).collect();
            chain.feed_i8(&iq, &mut scratch, &mut want);
        }
        chain.finish(&mut want);

        let status = Arc::new(Mutex::new(HackRfStatus::default()));
        let shared = Arc::new(Shared {
            status: status.clone(),
            dropped: AtomicU64::new(0),
            transfer_errors: AtomicU64::new(0),
            tag: HACKRF,
            failure: Mutex::new(None),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let (sh, stop2) = (shared.clone(), stop.clone());
        let got = Arc::new(Mutex::new(Vec::new()));
        let sink = got.clone();
        // no room in the queue: a buffer sent is a buffer in work
        let (tx, rx) = sync_channel::<Vec<u8>>(0);
        let thread = std::thread::spawn(move || {
            dsp(
                rx,
                sh,
                stop2,
                None,
                Chain::Atv(Box::new(new())),
                false,
                None,
                Box::new(move |p| sink.lock().expect("sink").extend_from_slice(p)),
                SpectrumAnalyzer::new(20e6, 1255.0, 1255.0, 17.0),
                None,
            )
        });
        let receiver = HackRfDvbt {
            status: status.clone(),
            shared,
            stop,
            threads: vec![thread],
        };
        for b in cs8.chunks(262_144) {
            tx.send(b.to_vec()).expect("receiver runs");
        }
        receiver.finish().expect("complete");
        let got = got.lock().expect("sink");
        assert!(
            !want.is_empty() && *got == want,
            "{} {}",
            got.len(),
            want.len()
        );
        assert_eq!(lock(&status).ok_packets as usize, want.len() / 188);
    }

    /// The USB reader ends when the radio is unplugged: the receiver must end too, with the
    /// error in the status and in the result.
    #[test]
    fn a_lost_radio_ends_the_receiver() {
        let (tx, rx) = sync_channel::<Vec<u8>>(1);
        drop(tx);
        let receiver = receiver(rx, Some(RxStream::lost_for_test()), None, 0);
        let t0 = Instant::now();
        while !receiver.finished() {
            assert!(t0.elapsed() < Duration::from_secs(20), "still running");
            std::thread::sleep(Duration::from_millis(10));
        }
        let st = receiver.status();
        assert!(!st.running);
        assert!(st.error.contains("unplugged"), "{}", st.error);
        let e = receiver.finish().expect_err("a lost radio is a failure");
        assert!(e.contains("unplugged"), "{e}");
    }

    /// Dropped transfers end a recording early: reception goes on, the result says so.
    #[test]
    fn a_recording_cut_short_is_a_failure() {
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("rec.cs8");
        let (tx, rx) = sync_channel::<Vec<u8>>(1);
        let receiver = receiver(rx, None, Some(path.clone()), 0);
        tx.send(vec![0; 262_144]).expect("first buffer");
        let t0 = Instant::now();
        while std::fs::metadata(&path).map_or(0, |m| m.len()) == 0 {
            assert!(t0.elapsed() < Duration::from_secs(20), "nothing recorded");
            std::thread::sleep(Duration::from_millis(10));
        }
        receiver.shared.dropped.fetch_add(1, Ordering::Relaxed);
        for _ in 0..3 {
            tx.send(vec![0; 262_144]).expect("reception goes on");
        }
        drop(tx);
        while !receiver.finished() {
            assert!(t0.elapsed() < Duration::from_secs(60), "still running");
            std::thread::sleep(Duration::from_millis(10));
        }
        let e = receiver.finish().expect_err("the recording is incomplete");
        assert!(e.contains("recording stopped"), "{e}");
        assert_eq!(std::fs::metadata(&path).expect("file").len(), 262_144);
    }

    /// Transfers dropped before the DSP thread was ready leave a gap too.
    #[test]
    fn drops_before_the_start_are_reported() {
        let dir = tempfile::tempdir().expect("tmp");
        let (tx, rx) = sync_channel::<Vec<u8>>(1);
        let receiver = receiver(rx, None, Some(dir.path().join("rec.cs8")), 1);
        tx.send(vec![0; 262_144]).expect("buffer");
        drop(tx);
        let t0 = Instant::now();
        while !receiver.finished() {
            assert!(t0.elapsed() < Duration::from_secs(20), "still running");
            std::thread::sleep(Duration::from_millis(10));
        }
        let e = receiver.finish().expect_err("the recording has a gap");
        assert!(e.contains("recording stopped"), "{e}");
    }

    /// So do transfers that failed.
    #[test]
    fn failed_transfers_end_a_recording() {
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("rec.cs8");
        let (tx, rx) = sync_channel::<Vec<u8>>(1);
        let receiver = receiver(rx, None, Some(path.clone()), 0);
        receiver.shared.transfer_errors.store(1, Ordering::Relaxed);
        tx.send(vec![0; 262_144]).expect("buffer");
        drop(tx);
        let t0 = Instant::now();
        while !receiver.finished() {
            assert!(t0.elapsed() < Duration::from_secs(20), "still running");
            std::thread::sleep(Duration::from_millis(10));
        }
        let e = receiver.finish().expect_err("the recording has a gap");
        assert!(e.contains("transfer(s) failed"), "{e}");
        assert_eq!(std::fs::metadata(&path).expect("file").len(), 0);
    }

    #[test]
    fn float_samples_scale_like_the_front_end() {
        for i in i8::MIN..=i8::MAX {
            assert_eq!(to_i8(f32::from(i) / 128.0), i);
        }
        assert_eq!((to_i8(1.5), to_i8(-1.5), to_i8(f32::NAN)), (127, -128, 0));
    }
}
