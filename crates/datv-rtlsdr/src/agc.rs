// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! Automatic gain, from the level of the samples.
//!
//! The tuner has a gain control of its own, but it does not know the converter's level: a strong
//! signal overloads the converter and is not received (measured with an R820T2: 42 % of the
//! samples clipped). This one looks at the samples. Between [`LOW_DBFS`] and [`HIGH_DBFS`] it
//! leaves the gain alone, since every change disturbs a symbol.

/// The gain to start with, dB.
pub const START_DB: f64 = 29.7;
/// Above this level (0 = a full scale sine) the peaks of an OFDM signal reach the limits.
const HIGH_DBFS: f64 = -8.0;
/// Below this one the converter's own noise starts to count.
const LOW_DBFS: f64 = -26.0;
/// What a change aims at.
const TARGET_DBFS: f64 = -15.0;
/// More samples than this at the limits are an overload, at any level.
const CLIPPED: f64 = 0.001;
/// Samples per measurement: 0.1 s.
const WINDOW: usize = 240_000;
/// Samples left out after a change: those on their way when it was made.
const SETTLE: usize = 160_000;
/// What it goes down by at least, dB: more than half the widest gap between the tuner's gains, so
/// that it always reaches the next one.
const LEAST_DB: f64 = 4.0;
/// Measurements in a row that must be low before the gain goes up. It goes down after one.
const LOW_WINDOWS: u32 = 5;

pub struct Agc {
    /// The gain set, dB.
    gain_db: f64,
    settle: usize,
    samples: usize,
    /// Of every [`STEP`]th value.
    values: u64,
    power: u64,
    clipped: u64,
    low: u32,
}

/// Only every so many values are measured: odd, so that both I and Q are.
const STEP: usize = 7;

impl Agc {
    pub fn new(gain_db: f64) -> Self {
        Self {
            gain_db,
            settle: SETTLE,
            samples: 0,
            values: 0,
            power: 0,
            clipped: 0,
            low: 0,
        }
    }

    /// Measures signed 8-bit I/Q; returns the gain to set when it should change. Tell
    /// [`Agc::set`] what came of it.
    pub fn feed(&mut self, iq: &[u8]) -> Option<f64> {
        let n = iq.len() / 2;
        if self.settle > 0 {
            self.settle = self.settle.saturating_sub(n);
            return None;
        }
        for &b in iq.iter().step_by(STEP) {
            let v = i64::from(b.cast_signed());
            self.values += 1;
            self.power += (v * v).cast_unsigned();
            self.clipped += u64::from(!(-127..=126).contains(&v));
        }
        self.samples += n;
        if self.samples < WINDOW {
            return None;
        }
        let values = self.values.max(1) as f64;
        let clipped = self.clipped as f64 / values;
        let full = 127.0 * 127.0 / 2.0;
        let level = 10.0 * (self.power as f64 / values / full).max(1e-6).log10();
        (self.samples, self.values, self.power, self.clipped) = (0, 0, 0, 0);
        if level > HIGH_DBFS || clipped > CLIPPED {
            self.low = 0;
            // clipped samples hide how strong the signal is
            let least = if clipped > 0.05 { 15.0 } else { LEAST_DB };
            return self.change((TARGET_DBFS - level).min(-least));
        }
        if level >= LOW_DBFS {
            self.low = 0;
            return None;
        }
        self.low += 1;
        if self.low < LOW_WINDOWS {
            return None;
        }
        self.low = 0;
        self.change(TARGET_DBFS - level)
    }

    fn change(&self, by_db: f64) -> Option<f64> {
        let range = crate::r82xx::GAIN_DB;
        let want = (self.gain_db + by_db).clamp(*range.start(), *range.end());
        (want != self.gain_db).then_some(want)
    }

    /// The gain is now `gain_db`.
    pub fn set(&mut self, gain_db: f64) {
        self.gain_db = gain_db;
        self.settle = SETTLE;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::r82xx::{nearest_gain, GAINS_DB10, GAIN_DB};

    /// Noise that is `dbfs` strong at 0 dB of gain, in transfers of 64 Ki samples, for
    /// `seconds`: the gains set, with their times.
    fn follow(agc: &mut Agc, dbfs: f64, seconds: f64) -> Vec<(f64, f64)> {
        let mut seed = 1u32;
        let mut uniform = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            f64::from(seed >> 8) / f64::from(1 << 24)
        };
        let gauss: Vec<f64> = (0..131_072)
            .map(|_| {
                (-2.0 * uniform().max(1e-9).ln()).sqrt() * (std::f64::consts::TAU * uniform()).cos()
            })
            .collect();
        let mut set = Vec::new();
        for k in 0..(seconds * 2.4e6 / 65_536.0) as usize {
            let rms = 127.0 / 2f64.sqrt() * 10f64.powf((dbfs + agc.gain_db) / 20.0);
            let iq: Vec<u8> = gauss
                .iter()
                .map(|g| ((g * rms).round() as i8).cast_unsigned())
                .collect();
            if let Some(want) = agc.feed(&iq) {
                let g = f64::from(nearest_gain(want)) / 10.0;
                agc.set(g);
                set.push((k as f64 * 65_536.0 / 2.4e6, g));
            }
        }
        set
    }

    #[test]
    fn settles_and_stays() {
        // from far too strong to very weak
        for dbfs in [5.0, -10.0, -30.0, -50.0, -90.0] {
            let mut agc = Agc::new(START_DB);
            let set = follow(&mut agc, dbfs, 6.0);
            let level = dbfs + agc.gain_db;
            let at_end = agc.gain_db == 49.6;
            assert!(
                (LOW_DBFS..HIGH_DBFS).contains(&level) || at_end,
                "{dbfs}: {set:?}"
            );
            assert!(set.len() <= 5, "{dbfs}: {set:?}");
            assert!(set.last().is_none_or(|s| s.0 < 2.0), "{dbfs}: {set:?}");
        }
    }

    /// A few clipped samples at a low level ask for the smallest change: it has to reach another
    /// gain of the tuner from every one.
    #[test]
    fn an_overload_always_lowers_the_gain() {
        let mut iq = vec![0u8; 2 * WINDOW];
        for v in iq.iter_mut().step_by(STEP * 200) {
            *v = 0x80;
        }
        for from in [-158, -86, -27].into_iter().chain(GAINS_DB10) {
            let mut agc = Agc::new(f64::from(from) / 10.0);
            agc.settle = 0;
            let want = agc.feed(&iq).expect("overloaded");
            assert!(nearest_gain(want) < from, "{from}: {want}");
        }
        let mut agc = Agc::new(*GAIN_DB.start());
        agc.settle = 0;
        assert_eq!(agc.feed(&iq), None);
    }

    #[test]
    fn leaves_a_usable_level_alone() {
        for level in [-24.0, -15.0, -10.0] {
            let mut agc = Agc::new(START_DB);
            assert_eq!(follow(&mut agc, level - START_DB, 4.0), []);
        }
    }

    #[test]
    fn follows_a_transmitter_switched_on() {
        let mut agc = Agc::new(START_DB);
        follow(&mut agc, -80.0, 3.0);
        assert_eq!(agc.gain_db, 49.6);
        let set = follow(&mut agc, -5.0, 3.0);
        assert!(set.last().is_some_and(|s| s.0 < 1.0), "{set:?}");
    }
}
