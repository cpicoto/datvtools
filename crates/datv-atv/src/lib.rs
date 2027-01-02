// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! Analogue amateur television, on FM (FM-ATV) as the Icom IC-905 sends it, or on AM (AM-ATV) as
//! television stations did: I/Q samples in, an MPEG transport stream with standard-definition
//! video and sound out.
//!
//! ```text
//! I/Q -> 20 Msps -> FM discriminator or AM carrier --+-> sync, NTSC / PAL -> MPEG-2 video -+-> TS
//!                                                    +-> sound subcarrier -> MP2 audio ----+
//! ```
//!
//! Unlike the digital modes there is no transport stream on the air. This crate makes one, so
//! that whatever shows the other signals shows this one too.
//!
//! There is no clock in here: time is counted in samples, so a recording gives the same stream
//! however fast it is played.

mod am;
mod audio;
pub mod detect;
mod dsp;
mod fm;
pub mod gen;
mod mp2;
mod mpeg2;
mod mux;
mod resample;
pub mod video;
mod worker;

use am::{AmFrontEnd, Sidebands};
use audio::AudioDecoder;
use fm::FmFrontEnd;
pub use mp2::{Mp2Encoder, FRAME as MP2_FRAME};
use mpeg2::VideoEncoder;
pub use mux::sound_packets;
use mux::Mux;
use resample::Resampler;
use worker::Worker;

pub use video::{Frame, System, VideoDecoder, VideoStatus};

/// The sample rate this receiver works at, whatever the radio's is: enough for the widest filter of the IC-905 (17 MHz).
pub const RATE_HZ: f64 = 20e6;
/// Channel widths taken (MHz), and the IC-905's widest, FIL 1.
pub const WIDTH_MHZ: std::ops::RangeInclusive<f64> = 4.0..=18.0;
pub const DEFAULT_WIDTH_MHZ: f64 = 17.0;
/// The filter tried on an FM signal that gives no picture with the one asked for (MHz). It lets less
/// noise through, and costs detail and the sound at 6.5 MHz.
pub const NARROW_WIDTH_MHZ: f64 = 10.0;
/// The channel of an AM signal with one sideband cut off, MHz: 6 in most countries with NTSC, up
/// to 8 with PAL.
pub const AM_WIDTH_MHZ: f64 = 8.0;
/// Video bit rates taken (kbit/s): up to the highest of MPEG-2 Main Level.
pub const VIDEO_KBPS: std::ops::RangeInclusive<u32> = 2000..=15000;
pub const DEFAULT_VIDEO_KBPS: u32 = 10000;

/// From the first line of a picture on the air to its place in the stream's time (s).
const DELAY: f64 = 0.15;
/// How much of the video's bit rate may wait to be sent (s): what is left of the delay after a
/// picture has been received and coded, with some room.
const BACKLOG: f64 = 0.085;

/// How the picture is on the carrier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AtvMode {
    #[default]
    Fm,
    /// With one sideband or both.
    Am,
}

impl AtvMode {
    /// The name in the status.
    pub fn name(self) -> &'static str {
        match self {
            AtvMode::Fm => "FM-ATV",
            AtvMode::Am => "AM-ATV",
        }
    }

    /// The usual places of the sound (MHz above the picture).
    fn sounds(self) -> &'static [f64] {
        match self {
            AtvMode::Fm => &[6.5, 6.0, 4.5],
            AtvMode::Am => &[4.5, 5.5, 6.0, 6.5],
        }
    }
}

/// Which sound subcarrier to listen to.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Sound {
    /// Whichever is there: 6.5, 6.0, on AM also 5.5, or (NTSC pictures only) 4.5 MHz.
    #[default]
    Auto,
    /// None: the stream has a silent sound channel.
    Off,
    /// This one (MHz).
    Mhz(f64),
}

impl std::str::FromStr for Sound {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "auto" => Ok(Sound::Auto),
            "off" => Ok(Sound::Off),
            _ => match s.parse::<f64>() {
                Ok(f) if (4.0..=8.0).contains(&f) => Ok(Sound::Mhz(f)),
                _ => Err("must be auto, off, or 4 to 8 (MHz)".into()),
            },
        }
    }
}

impl std::fmt::Display for Sound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Sound::Auto => f.write_str("auto"),
            Sound::Off => f.write_str("off"),
            Sound::Mhz(m) => write!(f, "{m}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AtvSettings {
    pub mode: AtvMode,
    /// The radio's sample rate, up to [`RATE_HZ`], and the width around its tuning in which it
    /// receives well (Hz).
    pub rate_hz: f64,
    pub usable_hz: f64,
    /// Width of the channel filter (MHz); a weak FM signal is also tried with
    /// [`NARROW_WIDTH_MHZ`]. On AM it is what the radio takes in of the signal.
    pub width_mhz: f64,
    /// How far the channel, or the picture carrier on AM, is below the radio's tuning (Hz).
    pub offset_hz: f64,
    pub sound: Sound,
    /// Bit rate of the video in the stream (kbit/s).
    pub video_kbps: u32,
}

impl Default for AtvSettings {
    fn default() -> Self {
        Self {
            mode: AtvMode::Fm,
            rate_hz: RATE_HZ,
            usable_hz: 0.9 * RATE_HZ,
            width_mhz: DEFAULT_WIDTH_MHZ,
            offset_hz: 0.0,
            sound: Sound::Auto,
            video_kbps: DEFAULT_VIDEO_KBPS,
        }
    }
}

/// State of the receiver.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AtvStatus {
    /// Pictures are being received and the stream runs.
    pub locked: bool,
    /// On AM `deviation_mhz` is 0, `centre_mhz` is where the carrier is, and `inverted` says that
    /// the sync pulses are where the carrier is weakest.
    pub video: VideoStatus,
    /// The sound subcarrier heard (MHz), and its peak deviation (kHz).
    pub sound_mhz: Option<f64>,
    pub sound_deviation_khz: f64,
    /// Width of the channel filter now (MHz).
    pub width_mhz: f64,
    /// Pictures and transport packets sent since the start.
    pub pictures: u64,
    pub packets: u64,
}

impl AtvStatus {
    /// For people, e.g. `NTSC 525/59.94 colour, sound 6.5 MHz`.
    pub fn describe(&self) -> String {
        let Some(sys) = self.video.system else {
            return String::new();
        };
        let picture = match sys {
            System::Ntsc => "NTSC 525/59.94",
            System::Pal => "PAL 625/50",
        };
        let colour = if self.video.colour {
            "colour"
        } else {
            "no colour"
        };
        let sound = match self.sound_mhz {
            Some(f) => format!("sound {f} MHz"),
            None => "no sound".into(),
        };
        format!("{picture} {colour}, {sound}")
    }
}

/// A step of samples for the radio thread.
struct Step {
    iq: Vec<(f32, f32)>,
    /// The picture is PAL.
    pal: bool,
    /// Width of the channel filter.
    width_mhz: f64,
}

/// What the radio thread makes of a step of samples: frequencies, sound at 48 kHz, and the
/// subcarrier it came from.
#[derive(Default)]
struct Demodulated {
    frequency: Vec<f32>,
    sound: Vec<f32>,
    subcarrier: Option<f64>,
    deviation_khz: f32,
    /// Of an AM signal: how far its carrier is off (MHz).
    carrier_mhz: Option<f64>,
}

/// The radio's samples as the picture signal at [`RATE_HZ`], with the sound on its subcarrier: in
/// MHz for FM; for AM in heights of the carrier's average, upside down.
pub struct Demodulator {
    resampler: Option<Resampler>,
    front: FrontEnd,
    resampled: Vec<(f32, f32)>,
}

enum FrontEnd {
    Fm(Box<FmFrontEnd>),
    Am(Box<AmFrontEnd>),
}

impl Demodulator {
    pub fn new(s: &AtvSettings) -> Self {
        let front = match s.mode {
            AtvMode::Fm => {
                let fm = FmFrontEnd::new(RATE_HZ, s.width_mhz * 1e6, s.offset_hz);
                FrontEnd::Fm(Box::new(fm))
            }
            AtvMode::Am => {
                let bands = Sidebands::new(s.offset_hz, s.usable_hz);
                FrontEnd::Am(Box::new(AmFrontEnd::new(RATE_HZ, s.offset_hz, bands)))
            }
        };
        Self {
            resampler: Resampler::new(s.rate_hz),
            front,
            resampled: Vec::new(),
        }
    }

    /// Appends to `out`.
    pub fn process(&mut self, iq: &[(f32, f32)], out: &mut Vec<f32>) {
        let iq = match self.resampler.as_mut() {
            Some(r) => {
                self.resampled.clear();
                r.process(iq, &mut self.resampled);
                &self.resampled
            }
            None => iq,
        };
        match &mut self.front {
            FrontEnd::Fm(f) => f.process(iq, out),
            FrontEnd::Am(f) => f.process(iq, out),
        }
    }

    /// Another channel filter for FM.
    fn set_width(&mut self, width_mhz: f64) {
        if let FrontEnd::Fm(f) = &mut self.front {
            f.set_width(RATE_HZ, width_mhz * 1e6);
        }
    }

    /// How far the carrier of an AM signal is off (MHz); `None` for FM.
    pub fn carrier_mhz(&self) -> Option<f64> {
        match &self.front {
            FrontEnd::Fm(_) => None,
            FrontEnd::Am(f) => Some(f.carrier_hz() / 1e6),
        }
    }
}

/// Chooses the channel filter for FM: near the noise the narrow one still gives a picture when the
/// wide one does not.
struct Width {
    wide: f64,
    narrow: Option<f64>,
    now: f64,
    /// How long the wrong one may have been in use (s).
    since: f64,
    /// How long a good picture is watched before the wide one is tried again (s): longer each time
    /// that this was a mistake.
    patience: f64,
}

impl Width {
    /// Without a picture they take turns: this long for the wide and the narrow one (s). A picture takes
    /// a tenth of a second, but up to half a second at the least signal that gives one.
    const TURNS: (f64, f64) = (0.4, 0.8);
    /// A picture this good (dB) in the narrow filter is far from the noise in the wide one too.
    const GOOD_DB: f64 = 20.0;

    fn new(s: &AtvSettings) -> Self {
        let narrow = s.mode == AtvMode::Fm && s.width_mhz > NARROW_WIDTH_MHZ + 1.0;
        Self {
            wide: s.width_mhz,
            narrow: narrow.then_some(NARROW_WIDTH_MHZ),
            now: s.width_mhz,
            since: 0.0,
            patience: 1.0,
        }
    }

    /// The width for the samples after these `seconds`.
    fn next(&mut self, seconds: f64, running: bool, snr_db: f64) -> f64 {
        let Some(narrow) = self.narrow else {
            return self.now;
        };
        let is_narrow = self.now < self.wide;
        let limit = if !running {
            if is_narrow {
                Self::TURNS.1
            } else {
                Self::TURNS.0
            }
        } else if is_narrow && snr_db >= Self::GOOD_DB {
            self.patience
        } else {
            self.since = 0.0;
            return self.now;
        };
        self.since += seconds;
        if self.since >= limit {
            self.since = 0.0;
            if is_narrow && running {
                self.patience = (4.0 * self.patience).min(300.0);
            }
            self.now = if is_narrow { self.wide } else { narrow };
        }
        self.now
    }
}

/// Samples in a step (3 ms) at [`RATE_HZ`]: short, so that the stream comes evenly.
const STEP: usize = 1 << 16;

/// Steps that the radio thread may be ahead: decoding a field takes longer than a step.
const AHEAD: usize = 4;

/// The whole chain. Works in steps of 3 ms on three threads: demodulating ([`AHEAD`] steps ahead),
/// decoding the picture (the caller's thread), coding the picture (a step behind).
pub struct AtvReceiver {
    settings: AtvSettings,
    /// Input samples in a step.
    step_size: usize,
    /// Input that does not fill a step yet.
    pending: Vec<(f32, f32)>,
    radio: Worker<Step, Demodulated>,
    width: Width,
    video: VideoDecoder,
    /// A picture, and how many bits it may take.
    coder: Worker<(Frame, usize), (f64, Vec<u8>)>,
    audio_encoder: Mp2Encoder,
    mux: Mux,
    /// Input samples and 48 kHz samples used so far.
    samples: u64,
    sound_samples: u64,
    /// Number of the first 48 kHz sample in the next audio frame.
    frame_from: u64,
    status: AtvStatus,
    pictures: Vec<Frame>,
    sound_frames: Vec<Vec<u8>>,
}

impl AtvReceiver {
    /// Fails if the system gives it no threads.
    pub fn new(settings: AtvSettings) -> std::io::Result<Self> {
        let video_rate = f64::from(settings.video_kbps) * 1e3;
        // packet headers, sound, tables and clock, and some room for the video to catch up
        let rate = video_rate * 1.05 + 400e3;
        let mut demodulator = Demodulator::new(&settings);
        // where the signal ends, or what the radio takes in of it
        let highest = match settings.mode {
            AtvMode::Fm => f64::INFINITY,
            AtvMode::Am => Sidebands::new(settings.offset_hz, settings.usable_hz).above / 1e6 - 0.1,
        };
        let mut audio = AudioDecoder::new(settings.sound, settings.mode.sounds(), highest);
        let step_size = ((STEP as f64 * settings.rate_hz / RATE_HZ) as usize).max(1);
        let width = Width::new(&settings);
        let mut width_now = width.now;
        let mut encoder = VideoEncoder::new(settings.video_kbps * 1000);
        Ok(Self {
            settings,
            step_size,
            pending: Vec::with_capacity(step_size),
            radio: Worker::new("atv-radio", move |s: Step| {
                let mut d = Demodulated::default();
                if s.width_mhz != width_now {
                    width_now = s.width_mhz;
                    demodulator.set_width(width_now);
                }
                demodulator.process(&s.iq, &mut d.frequency);
                d.carrier_mhz = demodulator.carrier_mhz();
                audio.feed(&d.frequency, s.pal, &mut d.sound);
                d.subcarrier = audio.subcarrier();
                d.deviation_khz = audio.deviation_khz();
                d
            })?,
            width,
            video: VideoDecoder::new(),
            coder: Worker::new("atv-coder", move |(f, limit): (Frame, usize)| {
                (f.at, encoder.encode(&f, limit))
            })?,
            audio_encoder: Mp2Encoder::new(),
            mux: Mux::new(rate),
            samples: 0,
            sound_samples: 0,
            frame_from: 0,
            status: AtvStatus::default(),
            pictures: Vec::new(),
            sound_frames: Vec::new(),
        })
    }

    pub fn mode(&self) -> AtvMode {
        self.settings.mode
    }

    pub fn status(&self) -> AtvStatus {
        self.status
    }

    /// Takes I/Q samples at the radio's rate, appends whole transport packets to `out`. The stream does
    /// not depend on how the samples are cut into calls.
    pub fn feed(&mut self, mut iq: &[(f32, f32)], out: &mut Vec<u8>) {
        while !iq.is_empty() {
            let (part, rest) = iq.split_at(iq.len().min(self.step_size - self.pending.len()));
            self.pending.extend_from_slice(part);
            iq = rest;
            if self.pending.len() == self.step_size {
                let empty = Vec::with_capacity(self.step_size);
                let step = std::mem::replace(&mut self.pending, empty);
                self.step(step, out);
            }
        }
    }

    /// The input has ended: appends what is still to be sent.
    pub fn finish(&mut self, out: &mut Vec<u8>) {
        let rest = std::mem::take(&mut self.pending);
        self.step(rest, out);
        // as often as steps are still open, and once for the last picture
        for _ in 0..=AHEAD {
            self.step(Vec::new(), out);
        }
        let from = out.len();
        self.mux.finish(out);
        self.status.packets += ((out.len() - from) / 188) as u64;
    }

    fn step(&mut self, iq: Vec<(f32, f32)>, out: &mut Vec<u8>) {
        let from = out.len();
        let pal = self.video.status().system == Some(System::Pal);
        let last = if self.radio.open() == AHEAD {
            self.radio.take()
        } else {
            None
        };
        let last = last.unwrap_or_default();
        self.radio.give(Step {
            iq,
            pal,
            width_mhz: self.width.now,
        });
        self.samples += last.frequency.len() as u64;
        let now = self.samples as f64 / RATE_HZ;

        self.video.set_sound(match self.settings.sound {
            Sound::Mhz(f) => Some(f),
            _ => last.subcarrier,
        });
        self.video.feed(&last.frequency, &mut self.pictures);

        while let Some((at, data)) = self.coder.take() {
            if self.mux.running() {
                self.mux.picture(at / RATE_HZ + DELAY, &data);
                self.status.pictures += 1;
            }
        }
        let running = self.video.running();
        if running && !self.mux.running() {
            self.mux.start(now);
            self.audio_encoder.restart();
            self.frame_from = self.sound_samples;
        } else if !running && self.mux.running() {
            self.mux.stop();
        }
        if self.mux.running() {
            for f in self.pictures.drain(..) {
                let budget = f64::from(self.settings.video_kbps) * 1e3 * BACKLOG;
                let limit = (budget - self.mux.backlog() as f64).max(budget / 4.0);
                self.coder.give((f, limit as usize));
            }
            self.audio_encoder.feed(&last.sound, &mut self.sound_frames);
            for f in self.sound_frames.drain(..) {
                self.mux.sound(self.frame_from as f64 / 48e3 + DELAY, &f);
                self.frame_from += mp2::FRAME as u64;
            }
            self.mux.send(now, out);
        }
        self.pictures.clear();
        self.sound_samples += last.sound.len() as u64;
        self.status.locked = running;
        self.status.video = self.video.status();
        if let Some(mhz) = last.carrier_mhz {
            self.status.video.deviation_mhz = 0.0;
            self.status.video.centre_mhz = mhz;
        }
        let seconds = last.frequency.len() as f64 / RATE_HZ;
        let snr_db = self.status.video.snr_db;
        self.status.width_mhz = self.width.next(seconds, running, snr_db);
        self.status.sound_mhz = last.subcarrier;
        self.status.sound_deviation_khz = f64::from(last.deviation_khz);
        self.status.packets += ((out.len() - from) / 188) as u64;
    }
}
