// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! Is there analogue television on a frequency? Told from a few milliseconds of samples by what
//! every such signal has and no other: a pulse of 4.7 us at one end of its range, once a line, at
//! exactly the line rate of 525 or 625 lines.

use crate::am::{carrier, REACH_HZ, SHARE};
use crate::dsp::low_pass;
use crate::fm::FmFrontEnd;
use crate::{AtvMode, System};

/// The time looked at: about 190 lines.
pub const LOOK_SEC: f64 = 0.012;
/// The least width (MHz) in which FM is looked for: a narrower band cuts too much of it off.
pub const LEAST_FM_MHZ: f64 = 8.0;
/// Steps a line is cut into: half a microsecond each.
const STEPS: usize = 128;
/// The sync pulse without its edges, in steps.
const TIP: usize = 8;
/// An FM signal's middle is at most this far from the frequency (MHz). It moves with the picture.
const FM_REACH_MHZ: f64 = 3.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Found {
    pub mode: AtvMode,
    pub system: System,
}

/// Looks for a signal `offset_hz` below the tuning of a radio that takes in `usable_hz`.
pub fn detect(iq: &[(f32, f32)], rate_hz: f64, offset_hz: f64, usable_hz: f64) -> Option<Found> {
    // FM first: a filter's slope makes AM of it, but nothing makes FM of AM
    let fm = || {
        let width = usable_hz - 2.0 * offset_hz.abs();
        if width < LEAST_FM_MHZ * 1e6 {
            return None;
        }
        let mut f = Vec::with_capacity(iq.len());
        FmFrontEnd::new(rate_hz, width.min(17e6), offset_hz).process(iq, &mut f);
        let mean = f.iter().map(|v| f64::from(*v)).sum::<f64>() / f.len().max(1) as f64;
        let k = ((rate_hz / 2.4e6) as usize).max(1);
        let v: Vec<f32> = f
            .chunks_exact(k)
            .map(|c| c.iter().sum::<f32>() / k as f32)
            .collect();
        let (system, height) = line_sync(&v, rate_hz / k as f64)?;
        // sync pulses of less than 0.1 MHz are no picture
        (mean.abs() < FM_REACH_MHZ && height > 0.1).then_some(Found {
            mode: AtvMode::Fm,
            system,
        })
    };
    let am = || {
        let (z, rate) = narrow(iq, rate_hz, offset_hz);
        let (_, share, level) = carrier(&z, rate, REACH_HZ)?;
        if share < SHARE {
            return None;
        }
        let v: Vec<f32> = z.iter().map(|v| v.0.hypot(v.1)).collect();
        let (system, height) = line_sync(&v, rate)?;
        (height > 0.05 * level).then_some(Found {
            mode: AtvMode::Am,
            system,
        })
    };
    fm().or_else(am)
}

/// The band up to about 0.8 MHz on both sides of the channel's middle, at 2.4 Msps or a little more.
fn narrow(iq: &[(f32, f32)], rate_hz: f64, offset_hz: f64) -> (Vec<(f32, f32)>, f64) {
    let k = ((rate_hz / 2.4e6) as usize).max(1);
    let h: Vec<f32> = low_pass(12 * k + 1, 0.9e6 / rate_hz)
        .into_iter()
        .map(|v| v as f32)
        .collect();
    let mut phase = 0.0f64;
    let turned: Vec<(f32, f32)> = iq
        .iter()
        .map(|v| {
            let (s, c) = (phase * std::f64::consts::TAU).sin_cos();
            let (s, c) = (s as f32, c as f32);
            phase = (phase + offset_hz / rate_hz).fract();
            (v.0 * c - v.1 * s, v.0 * s + v.1 * c)
        })
        .collect();
    let out = turned
        .windows(h.len())
        .step_by(k)
        .map(|w| {
            w.iter()
                .zip(&h)
                .fold((0.0, 0.0), |a, (v, h)| (a.0 + v.0 * h, a.1 + v.1 * h))
        })
        .collect();
    (out, rate_hz / k as f64)
}

/// The line standard of a picture signal of either polarity, and the height of its sync pulses.
fn line_sync(v: &[f32], rate_hz: f64) -> Option<(System, f64)> {
    [System::Ntsc, System::Pal]
        .into_iter()
        .filter_map(|s| Some((s, sync_height(v, rate_hz * s.line_us() / 1e6)?)))
        .max_by(|a, b| a.1.total_cmp(&b.1))
}

/// Lays the lines (of `period` samples) over each other and looks for the sync pulse in their mean.
fn sync_height(v: &[f32], period: f64) -> Option<f64> {
    let lines = v.len() as f64 / period;
    if lines < 50.0 {
        return None;
    }
    // number, sum and sum of squares in each step
    let mut sums = vec![[0.0f64; 3]; STEPS];
    for (n, x) in v.iter().enumerate() {
        let x = f64::from(*x);
        if x.is_finite() {
            let k = ((n as f64 / period).fract() * STEPS as f64) as usize;
            for (s, a) in sums[k.min(STEPS - 1)].iter_mut().zip([1.0, x, x * x]) {
                *s += a;
            }
        }
    }
    if sums.iter().any(|s| s[0] < 10.0) {
        return None;
    }
    let means: Vec<f64> = sums.iter().map(|s| s[1] / s[0]).collect();
    let at = |k: usize| means[k % STEPS];
    let window = |from: usize, n: usize| (from..from + n).map(at).sum::<f64>() / n as f64;
    [1.0, -1.0]
        .into_iter()
        .filter_map(|sign| {
            let from = (0..STEPS)
                .min_by(|&a, &b| (sign * window(a, TIP)).total_cmp(&(sign * window(b, TIP))))?;
            let tip = window(from, TIP);
            // blanking: after the burst, and in the 1.5 us before the pulse, where the picture
            // may still show in a narrow band
            let after = window(from + TIP + 6, 4);
            let before = window(from + STEPS - 3, 2);
            let height = sign * (after - tip);
            let flat = (from..from + TIP).all(|k| (at(k) - tip).abs() < 0.2 * height);
            let even = (before - after).abs() < 0.6 * height;
            // how much the lines differ there: the pulses of a picture are all alike
            let spread = (from..from + TIP)
                .map(|k| {
                    let s = sums[k % STEPS];
                    s[2] / s[0] - (s[1] / s[0]).powi(2)
                })
                .sum::<f64>()
                / TIP as f64;
            let error = (spread.max(0.0) / lines).sqrt();
            (height > 12.0 * error && height > 0.0 && flat && even).then_some(height)
        })
        .max_by(f64::total_cmp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gen::{at_rate, Noise, TestSignal};

    #[test]
    fn finds_both_kinds_of_ntsc() {
        finds_both_kinds(System::Ntsc);
    }

    #[test]
    fn finds_both_kinds_of_pal() {
        finds_both_kinds(System::Pal);
    }

    fn finds_both_kinds(system: System) {
        {
            for cnr_db in [30.0, 10.0] {
                for deviation_mhz in [2.0, -5.0] {
                    let s = TestSignal {
                        cnr_db,
                        deviation_mhz,
                        ..TestSignal::new(system)
                    };
                    let x = at_rate(&s.fm(0.02), 128e6 / 7.0, 1.75e6);
                    let got = detect(&x, 128e6 / 7.0, 1.75e6, 14e6);
                    let mode = AtvMode::Fm;
                    assert_eq!(got, Some(Found { mode, system }), "{s:?}");
                }
                for whole in [true, false] {
                    let s = TestSignal {
                        cnr_db,
                        offset_mhz: 0.03,
                        sound: Some((4.5, 25.0)),
                        ..TestSignal::new(system)
                    };
                    for (rate, offset, usable) in [
                        (2.4e6, 0.0, 2.3e6),
                        (96e6 / 7.0, 0.0, 11e6),
                        (128e6 / 7.0, 1.75e6, 14e6),
                    ] {
                        let x = at_rate(&s.am(0.02, whole), rate, offset);
                        let got = detect(&x, rate, offset, usable);
                        let mode = AtvMode::Am;
                        assert_eq!(got, Some(Found { mode, system }), "{s:?} {rate}");
                    }
                }
            }
        }
    }

    #[test]
    fn finds_nothing_else() {
        let mut rng = Noise::new(21);
        let mut phase = 0.0;
        for k in 0..60 {
            let n = (LOOK_SEC * 18e6) as usize;
            let x: Vec<(f32, f32)> = (0..n)
                .map(|i| {
                    let (a, b) = (rng.gauss() as f32, rng.gauss() as f32);
                    let t = i as f64 / 18e6;
                    // noise, a carrier in noise, a voice channel, and one with 50 Hz hum
                    let f = [0.0, 0.0, 3e3 * (6000.0 * t).sin(), 0.0][k % 4];
                    let level = [0.0, 5.0, 5.0, 5.0 + (314.0 * t).sin()][k % 4];
                    phase = (phase + f / 18e6) % 1.0;
                    let (s, c) = (std::f64::consts::TAU * phase).sin_cos();
                    (a + (level * c) as f32, b + (level * s) as f32)
                })
                .collect();
            assert_eq!(detect(&x, 18e6, 0.0, 15e6), None, "{k}");
        }
    }
}
