// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! FM-ATV and AM-ATV test signals as I/Q samples, for tests without a radio. Only ever writes samples to
//! memory: nothing here can transmit.

use std::f64::consts::{PI, TAU};

use crate::dsp::{low_pass, sinc_window};
use crate::video::System;
use crate::RATE_HZ;

/// Gaussian noise that is the same on every computer up to rounding.
pub struct Noise(u64);

impl Noise {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn uniform(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Mean 0, variance 1.
    pub fn gauss(&mut self) -> f64 {
        let r = (-2.0 * (1.0 - self.uniform()).ln()).sqrt();
        r * (TAU * self.uniform()).cos()
    }
}

/// What to send.
#[derive(Debug, Clone)]
pub struct TestSignal {
    pub system: System,
    /// Sync tip to peak white, MHz; negative puts the sync at the high frequency.
    pub deviation_mhz: f64,
    /// Sound subcarrier (MHz) and its deviation (kHz); a 1 kHz tone.
    pub sound: Option<(f64, f64)>,
    /// Without colour: grey bars.
    pub colour: bool,
    /// Carrier to noise in the 20 MHz of the samples, dB.
    pub cnr_db: f64,
    /// The carrier (middle of the video signal) over the middle of the samples, MHz.
    pub offset_mhz: f64,
    /// The radio's DC offset, as a share of the carrier.
    pub dc: f64,
}

impl TestSignal {
    pub fn new(system: System) -> Self {
        Self {
            system,
            deviation_mhz: 5.0,
            sound: Some((6.5, 50.0)),
            colour: true,
            cnr_db: 30.0,
            offset_mhz: 0.0,
            dc: 0.0,
        }
    }

    /// `seconds` of it on FM as I/Q at 20 Msps, full scale 1.
    pub fn fm(&self, seconds: f64) -> Vec<(f32, f32)> {
        self.cs8(seconds)
            .chunks_exact(2)
            .map(|p| (f32::from(p[0] as i8) / 128.0, f32::from(p[1] as i8) / 128.0))
            .collect()
    }

    /// `seconds` of it as AM with negative modulation, the picture carrier `offset_mhz` from the
    /// middle: with both sidebands `whole`, or with the lower one cut off 0.75 MHz from the
    /// carrier. The sound is a carrier of its own, 14 dB below the sync pulses. `cnr_db` counts
    /// from the sync pulses. (`deviation_mhz` and `dc` are not used.)
    pub fn am(&self, seconds: f64, whole: bool) -> Vec<(f32, f32)> {
        let n = (seconds * RATE_HZ) as usize;
        let mut rng = Noise::new(6);
        let level = 0.7;
        let noise = level * 10f64.powf(-self.cnr_db / 20.0) / 2f64.sqrt();
        let video = Composite::new(self.system, self.colour);
        let mut x: Vec<(f32, f32)> = (0..n)
            .map(|i| {
                let v = video.at(i as f64 / RATE_HZ);
                ((level * (1.0 - 0.875 * v)) as f32, 0.0)
            })
            .collect();
        if !whole {
            // from 1 MHz below to 5.5 MHz above
            x = filter(&x, 3.25e6, -2.25e6);
        }
        let mut sound_phase = 0.0f64;
        for (i, v) in x.iter_mut().enumerate() {
            let t = i as f64 / RATE_HZ;
            let (mut a, mut b) = (f64::from(v.0), f64::from(v.1));
            if let Some((mhz, khz)) = self.sound {
                let tone = (TAU * 1000.0 * t).sin();
                sound_phase = (sound_phase + (mhz + khz / 1e3 * tone) * 1e6 / RATE_HZ).fract();
                let (s, c) = (TAU * sound_phase).sin_cos();
                a += 0.2 * level * c;
                b += 0.2 * level * s;
            }
            let (s, c) = (TAU * (self.offset_mhz * 1e6 * t + 0.1).fract()).sin_cos();
            *v = (
                (a * c - b * s + noise * rng.gauss()) as f32,
                (a * s + b * c + noise * rng.gauss()) as f32,
            );
        }
        x
    }

    /// `seconds` of the signal as signed 8-bit I/Q at 20 Msps. The picture is
    /// [`bars`] with a white line across, 100 lines from its top.
    pub fn cs8(&self, seconds: f64) -> Vec<u8> {
        let n = (seconds * RATE_HZ) as usize;
        let mut out = Vec::with_capacity(2 * n);
        let mut rng = Noise::new(5);
        let level = 60.0;
        let noise = level * 10f64.powf(-self.cnr_db / 20.0) / 2f64.sqrt();
        let (mut phase, mut sound_phase) = (0.0f64, 0.0f64);
        let video = Composite::new(self.system, self.colour);
        for i in 0..n {
            let t = i as f64 / RATE_HZ;
            // 0 at the sync tips, 1 at peak white
            let mut f = self.offset_mhz + self.deviation_mhz * (video.at(t) - 0.5);
            if let Some((mhz, khz)) = self.sound {
                let tone = (TAU * 1000.0 * t).sin();
                sound_phase = (sound_phase + (mhz + khz / 1e3 * tone) * 1e6 / RATE_HZ).fract();
                f += 0.1 * self.deviation_mhz.abs() * (TAU * sound_phase).sin();
            }
            phase = (phase + f * 1e6 / RATE_HZ).fract();
            let (s, c) = (TAU * phase).sin_cos();
            for v in [c + self.dc, s - self.dc] {
                let v = level * v + noise * rng.gauss();
                out.push(v.round().clamp(-128.0, 127.0) as i8 as u8);
            }
        }
        out
    }
}

/// R, G and B of eight bars, white to black, at 75 %.
pub fn bars(colour: bool) -> [[f64; 3]; 8] {
    std::array::from_fn(|k| {
        let c = [k % 4 < 2, k < 4, k % 2 == 0].map(|on| if on { 0.75 } else { 0.0 });
        if colour {
            c
        } else {
            [0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2]; 3]
        }
    })
}

/// The composite signal of a still picture.
/// Lets through what is within `width_hz` of `-centre_hz`.
fn filter(x: &[(f32, f32)], width_hz: f64, centre_hz: f64) -> Vec<(f32, f32)> {
    let h: Vec<(f32, f32)> = low_pass(97, width_hz / RATE_HZ)
        .iter()
        .enumerate()
        .map(|(i, h)| {
            let (s, c) = (TAU * centre_hz / RATE_HZ * (i as f64 - 48.0)).sin_cos();
            ((h * c) as f32, (h * s) as f32)
        })
        .collect();
    let mut long = vec![(0.0, 0.0); 48];
    long.extend_from_slice(x);
    long.resize(x.len() + 96, (0.0, 0.0));
    // (the taps are met in the order of time, so the band is mirrored)
    long.windows(97)
        .map(|w| {
            w.iter().zip(&h).fold((0.0, 0.0), |a, (v, h)| {
                (a.0 + v.0 * h.0 - v.1 * h.1, a.1 + v.0 * h.1 + v.1 * h.0)
            })
        })
        .collect()
}

/// What a radio at `rate_hz`, tuned `offset_hz` above the middle, makes of I/Q at 20 Msps.
pub fn at_rate(x: &[(f32, f32)], rate_hz: f64, offset_hz: f64) -> Vec<(f32, f32)> {
    const TAPS: usize = 96;
    const STEPS: usize = 256;
    let turned: Vec<(f32, f32)> = x
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let (s, c) = (TAU * (offset_hz / RATE_HZ * i as f64).fract()).sin_cos();
            let (s, c) = (s as f32, c as f32);
            (v.0 * c + v.1 * s, v.1 * c - v.0 * s)
        })
        .collect();
    let half = TAPS as f64 / 2.0;
    let cutoff = (0.47 * rate_hz / RATE_HZ).min(0.5);
    let filters: Vec<Vec<f32>> = (0..STEPS)
        .map(|k| {
            (0..TAPS)
                .map(|i| {
                    let x = i as f64 - (half - 1.0) - k as f64 / STEPS as f64;
                    sinc_window(x, half, cutoff) as f32
                })
                .collect()
        })
        .collect();
    let count = ((x.len().saturating_sub(TAPS)) as f64 * rate_hz / RATE_HZ) as usize;
    (0..count)
        .map(|n| {
            let p = n as f64 * RATE_HZ / rate_hz;
            let h = &filters[(p.fract() * STEPS as f64) as usize];
            turned[p as usize..][..TAPS]
                .iter()
                .zip(h)
                .fold((0.0, 0.0), |a, (v, h)| (a.0 + v.0 * h, a.1 + v.1 * h))
        })
        .collect()
}

/// The same as signed 8-bit I/Q.
pub fn cs8(x: &[(f32, f32)]) -> Vec<u8> {
    x.iter()
        .flat_map(|v| [v.0, v.1])
        .map(|v| (v * 128.0).round() as i8 as u8)
        .collect()
}

struct Composite {
    system: System,
    colour: bool,
    /// Subcarrier frequency, Hz.
    fsc: f64,
    line: f64,
    /// Luma, U and V of the bars.
    yuv: [[f64; 3]; 8],
}

impl Composite {
    fn new(system: System, colour: bool) -> Self {
        let line = system.line_us() / 1e6;
        let fsc = match system {
            System::Ntsc => 227.5 / line,
            System::Pal => 4_433_618.75,
        };
        let yuv = bars(colour).map(|[r, g, b]| {
            let y = 0.299 * r + 0.587 * g + 0.114 * b;
            [y, 0.492_111 * (b - y), 0.877_283 * (r - y)]
        });
        Self {
            system,
            colour,
            fsc,
            line,
            yuv,
        }
    }

    /// The signal at `t` seconds, 0 (sync) to 1 (white).
    fn at(&self, t: f64) -> f64 {
        let half = self.line / 2.0;
        let lines = self.system.lines();
        let halves = (t / half) as u64;
        let h = halves % (2 * lines);
        let in_half = t - halves as f64 * half;
        // half line at which the vertical sync of this field starts is 0 here
        let (field, h) = (h / lines, h % lines);
        let edge = |at: f64, up: bool| {
            // 0.2 us from one level to the other
            let x = ((in_half - at) / 0.2e-6 + 0.5).clamp(0.0, 1.0);
            let s = 0.5 - 0.5 * (PI * x).cos();
            if up {
                s
            } else {
                1.0 - s
            }
        };
        let blank = self.system.sync_share();
        let (broad, equal) = match self.system {
            System::Ntsc => (6, 6),
            System::Pal => (5, 5),
        };
        // the level between tip and blanking, for a pulse that starts at 0
        let pulse = |width: f64| blank * (edge(0.0, false) + edge(width, true)).min(1.0);
        if h < broad {
            return pulse(half - 4.7e-6);
        }
        if h < broad + equal || h >= lines - equal {
            return pulse(2.35e-6);
        }
        // the second half of a line when it starts between two sync pulses
        let second = (h + field) % 2 == 1;
        let since = in_half + if second { half } else { 0.0 };
        let mut v = if second { blank } else { pulse(4.7e-6) };
        // lines are counted from the vertical sync, like in the receiver
        // (in the second field, the one it starts in the middle of)
        let l = ((h + field) / 2).saturating_sub(field);
        let us = since * 1e6;
        let (left, first, start) = match self.system {
            System::Ntsc => (122.0 / 13.5, 19, 5.3),
            System::Pal => (132.0 / 13.5, 22, 5.6),
        };
        let count = self.system.height() as u64 / 2;
        // the subcarrier: sin is U, cos is V
        let w = TAU * (self.fsc * t).fract();
        let sign = if self.system == System::Pal && halves / 2 % 2 == 1 {
            -1.0
        } else {
            1.0
        };
        if self.colour && l + 6 >= first {
            let cycles = match self.system {
                System::Ntsc => 9.0,
                System::Pal => 10.0,
            };
            let x = (us - start) * 1e-6 * self.fsc / cycles;
            if (0.0..1.0).contains(&x) {
                let ramp = (x * 8.0).min((1.0 - x) * 8.0).min(1.0);
                let (u, vv) = match self.system {
                    System::Ntsc => (-1.0, 0.0),
                    System::Pal => (-0.5f64.sqrt(), sign * 0.5f64.sqrt()),
                };
                v += ramp * blank / 2.0 * (u * w.sin() + vv * w.cos());
            }
        }
        let x = (us - left) * 13.5 / 720.0;
        if (first..first + count).contains(&l) && (0.0..1.0).contains(&x) {
            let line = 2 * (l - first) + field;
            let bar = self.yuv[(x * 8.0) as usize];
            let [y, u, vv] = if line == 100 { [1.0, 0.0, 0.0] } else { bar };
            let (setup, span) = match self.system {
                System::Ntsc => (7.5 / 140.0, 92.5 / 140.0),
                System::Pal => (0.0, 0.7),
            };
            // bandwidth: a bar's edge takes 0.2 us
            let to_edge = ((x * 8.0).fract().min(1.0 - (x * 8.0).fract())) / 8.0 * 53.3;
            let soft = (to_edge / 0.1).min(1.0);
            v += setup + span * (y + soft * (u * w.sin() + sign * vv * w.cos()));
        }
        v
    }
}
