// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! Finds DATV signals in a spectrum: blocks with the flat top and the steep edges of
//! OFDM, whose width is the occupied width of a channel the receiver can decode.
//!
//! [`detect`] works on any [`Spectrum`]; [`SignalFinder`] makes one from the radio samples that
//! is fine enough for the narrowest channel (62.5 kHz: the 1024 bins published in the status are
//! 9 kHz wide, seven to a channel).
//!
//! How a signal is recognised:
//!
//! 1. A morphological opening (a running minimum, then a running maximum) removes everything
//!    narrower than [`OPENING_HZ`]: carriers and the radio's DC spike.
//! 2. From the strongest remaining point down, the block around it is cut at several depths
//!    below its top, so that neither a sloping channel nor the transmitter's own shoulders
//!    decide where it ends.
//! 3. Both edges are measured where the power is halfway between the block and what lies just
//!    beside it. Both must be steep, and the block must stand out against *both* sides. That
//!    comparison is local: it needs no noise floor for the whole span, which a wide signal can
//!    nearly fill.
//! 4. The width must be that of a channel in [`BANDWIDTHS_MHZ`].
//!
//! A block that is the weaker mirror image of another around the radio's tuning, or a much weaker
//! copy close beside it, is left out. So is the shape of the band the radio samples.
//!
//! The very narrow channels ([`VERY_NARROW_MHZ`]) are looked for apart from the others, in a finer
//! spectrum of the surroundings of one frequency ([`SignalFinder::near`]), so that they
//! change nothing about how the others are found.
//!
//! The width says which bandwidth a signal has, not which standard (except 1.7 MHz, DVB-T2
//! only): the demodulators decide that.

use datv_dvbt::params::{NARROW_MHZ, VERY_NARROW_MHZ};
use datv_dvbt::Complex32;
use serde::Serialize;

use crate::receiver::{half_occupied_hz, is_1_7, Standard};
use crate::spectrum::{Spectrum, SpectrumAnalyzer};

/// The bandwidths of 1 MHz and more that are looked for. The receiver takes any value from 1 to
/// 8 MHz; finding a signal needs a list, and these are the ones in use. The narrow channels
/// ([`NARROW_MHZ`]) are looked for too.
pub const BANDWIDTHS_MHZ: [f64; 11] = [1.0, 1.5, 1.7, 2.0, 2.5, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];

/// A bandwidth a signal can have, and the standards sent in it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Candidate {
    pub bandwidth_mhz: f64,
    pub standards: Vec<Standard>,
}

/// One signal found.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Signal {
    /// The middle between its edges.
    pub centre_mhz: f64,
    /// Width between its edges.
    pub occupied_mhz: f64,
    /// Power density in the signal over that of the noise beside it, dB. It does not depend on
    /// the resolution of the spectrum.
    pub level_db: f64,
    /// The bandwidths this width fits, best first. Never empty.
    pub candidates: Vec<Candidate>,
}

/// Anything narrower than this is a carrier, not a channel (the narrowest is 59 kHz wide).
const OPENING_HZ: f64 = 18e3;
/// Running average over the bins before anything else.
const SMOOTH_HZ: f64 = 4e3;

/// What is looked for in a spectrum, and how finely.
struct Search {
    opening_hz: f64,
    smooth_hz: f64,
    widths_mhz: &'static [&'static [f64]],
    /// Leaves out a block whose top is rounder than this (dB) and that has others as strong on both
    /// sides: a piece of a wider signal that an echo has cut up. (Neighbouring channels have flat
    /// tops, as flat as so many bins show them.)
    round_db: Option<f64>,
}

/// The channels of 62.5 kHz and more.
const USUAL: Search = Search {
    opening_hz: OPENING_HZ,
    smooth_hz: SMOOTH_HZ,
    widths_mhz: &[&NARROW_MHZ, &BANDWIDTHS_MHZ],
    round_db: None,
};
/// The very narrow ones from 12.5 kHz (11.9 kHz wide) up. (Speech on SSB is narrower than the
/// opening.)
const FINE: Search = Search {
    opening_hz: 4e3,
    smooth_hz: 600.0,
    widths_mhz: &[VERY_NARROW_MHZ.split_at(1).1],
    round_db: Some(0.5),
};
/// The 5 kHz channel, 4.76 kHz wide, which the smoothing above would blur.
const FINEST: Search = Search {
    opening_hz: 2.5e3,
    smooth_hz: 300.0,
    widths_mhz: &[VERY_NARROW_MHZ.split_at(1).0],
    round_db: Some(1.0),
};
/// What is looked at beyond the farthest centre, each way: half the widest of them, and noise.
const FINE_MARGIN_MHZ: f64 = 0.035;

/// How far from `freq_mhz` (MHz) a very narrow channel may be: as far as two radios can be apart
/// (13 ppm were measured), at least as far as at 62.5 kHz and at most as far as a wide one. Others are
/// not reported: next to it there may be any number of voice channels.
pub(crate) fn very_narrow_off_mhz(freq_mhz: f64) -> f64 {
    (14e-6 * freq_mhz).clamp(0.005, 0.05)
}
/// Widest bins for them.
const FINE_BIN_HZ: f64 = 150.0;
/// A channel must cover this many bins to be told from a carrier and centred.
const MIN_BINS: f64 = 16.0;
/// Least height over both sides, dB.
const MIN_CONTRAST_DB: f64 = 2.5;
/// A width fits a bandwidth when it is off by up to this much (neighbours differ by 7 % at
/// least, so a width between two fits both).
const WIDTH_TOLERANCE: f64 = 0.06;
/// An I/Q image is this much weaker than its signal, or more (the HackRF: 25 dB and
/// more). Two channels of similar strength on either side of the radio's tuning are both real.
const IMAGE_DB: f64 = 15.0;
/// A copy of a signal beside it, this much weaker or more and at most [`COPY_WIDTHS`] widths
/// away, is a spurious emission of the transmitter (an amplified 32 kHz signal off air had them
/// 31 dB down, 1.5 widths to either side).
const COPY_DB: f64 = 25.0;
const COPY_WIDTHS: f64 = 5.0;
/// The radio's noise falls off towards both ends of the band it samples (HackRF Pro: 2.6 dB over
/// the last fifth), which leaves a block around the tuning, about as wide as a 7 or 8 MHz channel
/// at the lowest rates. A block that fills this much of the band, in its middle, must be higher.
const BAND_SHARE: f64 = 0.75;
const BAND_CONTRAST_DB: f64 = 6.0;
/// How far below its top a block is cut, dB.
const CUTS_DB: [f64; 7] = [2.0, 3.0, 5.0, 8.0, 12.0, 18.0, 25.0];

/// The occupied width of a channel, from the receiver's own formulas.
pub fn occupied_hz(bandwidth_mhz: f64) -> f64 {
    2.0 * half_occupied_hz(bandwidth_mhz)
}

/// The bandwidths whose occupied width fits `width_hz`, measured to about `error_hz`; best first.
fn candidates(width_hz: f64, error_hz: f64, search: &Search) -> Vec<Candidate> {
    let mut c: Vec<(f64, f64)> = search
        .widths_mhz
        .iter()
        .copied()
        .flatten()
        .map(|&bw| {
            let occ = occupied_hz(bw);
            (((width_hz - occ).abs() - error_hz).max(0.0) / occ, bw)
        })
        .filter(|&(off, _)| off <= WIDTH_TOLERANCE)
        .collect();
    c.sort_by(|a, b| {
        let d = |bw: f64| (width_hz / occupied_hz(bw)).ln().abs();
        d(a.1).total_cmp(&d(b.1))
    });
    c.into_iter()
        .map(|(_, bw)| Candidate {
            bandwidth_mhz: bw,
            standards: if is_1_7(bw) {
                vec![Standard::DvbT2]
            } else {
                vec![Standard::DvbT, Standard::DvbT2]
            },
        })
        .collect()
}

fn db(p: f64) -> f64 {
    10.0 * p.max(1e-20).log10()
}

/// Running minimum or maximum over `w` bins (odd), by the better of two values.
fn running(x: &[f64], w: usize, better: fn(f64, f64) -> bool) -> Vec<f64> {
    let h = w / 2;
    let mut out = Vec::with_capacity(x.len());
    // indices whose values are candidates for the coming windows, best first
    let mut q = std::collections::VecDeque::new();
    for i in 0..x.len() + h {
        if let Some(&v) = x.get(i) {
            while q.back().is_some_and(|&j: &usize| !better(x[j], v)) {
                q.pop_back();
            }
            q.push_back(i);
        }
        if i >= h {
            while q.front().is_some_and(|&j| j + w <= i) {
                q.pop_front();
            }
            out.push(q.front().map_or(0.0, |&j| x[j]));
        }
    }
    out
}

/// The part of a spectrum looked at, in linear power per bin.
struct View {
    /// Cumulative sum: `sum[i]` is the power of the bins before `i`.
    sum: Vec<f64>,
    /// Running average over `smooth` bins.
    avg: Vec<f64>,
    smooth: usize,
}

/// What a block measures.
struct Block {
    /// Edges in bins (fractional; bin `i` covers `i - 0.5` to `i + 0.5`).
    left: f64,
    right: f64,
    /// Power per bin inside, and just beside it.
    inside: f64,
    outside: f64,
}

impl View {
    fn new(lin: &[f64], smooth: usize) -> Self {
        let mut sum = Vec::with_capacity(lin.len() + 1);
        let mut s = 0.0;
        sum.push(0.0);
        for v in lin {
            s += v;
            sum.push(s);
        }
        let mut v = Self {
            sum,
            avg: Vec::new(),
            smooth,
        };
        v.avg = (0..lin.len()).map(|i| v.around(i, smooth)).collect();
        v
    }

    fn len(&self) -> usize {
        self.avg.len()
    }

    /// The typical power in the bins `a..b`: the median, which a carrier or the DC spike among
    /// them does not move.
    fn typical(&self, a: usize, b: usize) -> f64 {
        let b = b.clamp(1, self.len());
        let mut v = self.avg[a.min(b - 1)..b].to_vec();
        let mid = v.len() / 2;
        *v.select_nth_unstable_by(mid, f64::total_cmp).1
    }

    /// Average of `w` bins (odd) around `i`, fewer at the ends.
    fn around(&self, i: usize, w: usize) -> f64 {
        let n = self.sum.len() - 1;
        let (a, b) = (i.saturating_sub(w / 2), (i + w / 2 + 1).min(n));
        (self.sum[b] - self.sum[a]) / (b - a) as f64
    }

    /// The quietest stretch just beside the edge at bin `edge`: within 12 % of the width `w`,
    /// `dir` -1 for the left side and 1 for the right. `None` past the end of the view.
    ///
    /// The quietest, because a neighbour one channel spacing away leaves a gap of only 5 %.
    fn beside(&self, edge: usize, w: f64, dir: i64) -> Option<f64> {
        let s = ((0.012 * w) as usize).max(self.smooth) | 1;
        let from = s / 2 + self.smooth / 2 + 2;
        let to = from.max((0.12 * w) as usize) + 1;
        let mut best: Option<f64> = None;
        for k in from..=to {
            let i = edge as i64 + dir * k as i64;
            if i - ((s / 2) as i64) < 0 || i as usize + s / 2 >= self.len() {
                break;
            }
            let v = self.around(i as usize, s);
            best = Some(best.map_or(v, |b| b.min(v)));
        }
        best
    }

    /// Where the power, averaged over `s` bins, falls through `level` going out from `from`,
    /// between two bins.
    fn crossing(&self, from: usize, dir: i64, level: f64, s: usize) -> Option<f64> {
        let mut i = from as i64;
        loop {
            let next = i + dir;
            if next < 0 || next as usize >= self.len() {
                return None;
            }
            let (p, q) = (self.around(i as usize, s), self.around(next as usize, s));
            if q < level {
                let t = if p > level {
                    (p - level) / (p - q)
                } else {
                    0.0
                };
                return Some(i as f64 + dir as f64 * t);
            }
            i = next;
        }
    }

    /// Measures the block found at bins `a..=b`, or `None` when it is not shaped like OFDM.
    fn measure(&self, a: usize, b: usize) -> Option<Block> {
        let w = (b - a + 1) as f64;
        // over seven carriers of the 2K mode: in a wide channel they are lines with gaps between
        // them (4.5 kHz apart at 8 MHz), and one weak carrier is a notch as deep as an edge
        let smooth = self.smooth.max((w * 7.0 / 1705.0) as usize) | 1;
        let at = |f: f64| (a as f64 + f * w) as usize;
        let sides = [
            (a, -1, self.typical(at(0.05), at(0.15).max(at(0.05) + 1))),
            (b, 1, self.typical(at(0.85), at(0.95).max(at(0.85) + 1))),
        ];
        let mut edges = [0.0; 2];
        let mut out = [0.0; 2];
        for (k, (edge, dir, inner)) in sides.into_iter().enumerate() {
            let outer = self.beside(edge, w, dir)?;
            let height = db(inner) - db(outer);
            if height < MIN_CONTRAST_DB {
                return None;
            }
            // from a little inside, so that a block cut wide is measured too
            let start = at(if dir < 0 { 0.1 } else { 0.9 });
            let e = self.crossing(start, dir, (inner + outer) / 2.0, smooth)?;
            // steep: most of the step, or 10 dB of it (a strong transmitter has shoulders),
            // within 4 % of the width (and the blur) each way
            let reach = 0.04 * w + smooth as f64 + 1.0;
            let probe = |x: f64| {
                let i = (x.round().max(0.0) as usize).min(self.len() - 1);
                db(self.around(i, smooth))
            };
            let step = probe(e - dir as f64 * reach) - probe(e + dir as f64 * reach);
            if step < (0.65 * height).min(10.0) {
                return None;
            }
            edges[k] = e;
            out[k] = outer;
        }
        let [left, right] = edges;
        let width = right - left;
        if width < MIN_BINS {
            return None;
        }
        // filled from edge to edge: every tenth stands out against both sides
        let floor = db(out[0].max(out[1]));
        let seg = |k: usize| {
            let p = |x: f64| (left + width * (0.04 + 0.092 * x)).round() as usize;
            db(self.typical(p(k as f64), p(k as f64 + 1.0)))
        };
        let inside = self.typical(
            (left + 0.04 * width).round() as usize,
            (right - 0.04 * width).round() as usize,
        );
        let need = (0.3 * (db(inside) - floor)).max(0.5 * MIN_CONTRAST_DB);
        if (0..10).any(|k| seg(k) - floor < need) {
            return None;
        }
        Some(Block {
            left,
            right,
            inside,
            outside: (out[0] + out[1]) / 2.0,
        })
    }
}

/// The DATV signals in a spectrum, strongest first.
///
/// `usable_mhz` is the width around the centre in which the noise is flat, that is the radio's
/// baseband filter: the noise falls off outside it, and would look like a wide signal.
pub fn detect(s: &Spectrum, usable_mhz: f64) -> Vec<Signal> {
    detect_as(s, usable_mhz, &USUAL)
}

fn detect_as(s: &Spectrum, usable_mhz: f64, search: &Search) -> Vec<Signal> {
    let n = s.bins_db.len();
    if n < 64 || s.span_mhz <= 0.0 {
        return Vec::new();
    }
    let step = s.span_mhz * 1e6 / n as f64;
    let odd = |hz: f64, least: usize| ((hz / step) as usize).max(least) | 1;
    // bins lo..hi; the radio's tuning is bin n/2
    let half = ((usable_mhz * 1e6 / 2.0 / step) as usize).min(n / 2 - 1);
    let (lo, hi) = (n / 2 - half, n / 2 + half + 1);
    let lin: Vec<f64> = s.bins_db[lo..hi]
        .iter()
        .map(|&d| {
            // a float recording can hold infinities
            if d.is_finite() {
                10f64.powf(f64::from(d) / 10.0)
            } else {
                0.0
            }
        })
        .collect();
    let view = View::new(&lin, odd(search.smooth_hz, 1));
    let w = odd(search.opening_hz, 5);
    let open = running(&running(&view.avg, w, |a, b| a < b), w, |a, b| a > b);
    let open: Vec<f64> = open.into_iter().map(db).collect();
    let mut sorted = open.clone();
    sorted.sort_by(f64::total_cmp);
    // only where to stop looking: a signal is judged against its own surroundings
    // (2 %, as a signal may fill nearly all of the view)
    let floor = sorted[sorted.len() / 50];

    let mut order: Vec<usize> = (0..open.len()).collect();
    order.sort_by(|&a, &b| open[b].total_cmp(&open[a]));
    let mut done = vec![false; open.len()];
    let mut found: Vec<Block> = Vec::new();
    for seed in order {
        let top = open[seed];
        if top < floor + MIN_CONTRAST_DB {
            break;
        }
        if done[seed] {
            continue;
        }
        let mut first = None;
        let mut last = None;
        let mut hit = None;
        for cut in CUTS_DB {
            let level = top - cut;
            if level < floor + 0.5 && first.is_some() {
                break;
            }
            let mut a = seed;
            while a > 0 && open[a - 1] >= level {
                a -= 1;
            }
            let mut b = seed;
            while b + 1 < open.len() && open[b + 1] >= level {
                b += 1;
            }
            first.get_or_insert((a, b));
            if last == Some((a, b)) {
                continue;
            }
            last = Some((a, b));
            // a stronger signal found before reaches into it: this is its skirt
            if found
                .iter()
                .any(|f| f.left < b as f64 && f.right > a as f64)
            {
                break;
            }
            let fits =
                |m: &Block| !candidates((m.right - m.left) * step, 2.0 * step, search).is_empty();
            if let Some(m) = view.measure(a, b).filter(fits) {
                hit = Some(m);
                break;
            }
        }
        let (mut a, mut b) = first.unwrap_or((seed, seed));
        if let Some(m) = hit {
            a = a.min(m.left as usize);
            b = b.max((m.right.ceil() as usize).min(open.len() - 1));
            found.push(m);
        }
        done[a..=b].iter_mut().for_each(|d| *d = true);
    }

    let dc = (n / 2 - lo) as f64;
    let centre = |m: &Block| (m.left + m.right) / 2.0 - dc;
    let is_ghost = |m: &Block| {
        let width = m.right - m.left;
        found.iter().any(|f| {
            let weaker = db(f.inside) - db(m.inside);
            let mirrored = (centre(f) + centre(m)).abs() < 0.05 * width + 2.0;
            let beside = (centre(f) - centre(m)).abs() < COPY_WIDTHS * width;
            ((f.right - f.left) / width).ln().abs() < 0.1 + 2.0 / width
                && (mirrored && weaker >= IMAGE_DB || beside && weaker >= COPY_DB)
        })
    };
    let is_band = |m: &Block| {
        let width = m.right - m.left;
        width > BAND_SHARE * n as f64
            && centre(m).abs() < 0.03 * width
            && db(m.inside) - db(m.outside) < BAND_CONTRAST_DB
    };
    let is_piece = |m: &Block| {
        let width = m.right - m.left;
        // the strongest within 1.2 widths of an edge
        let strongest = |from: f64, to: f64| {
            let last = open.len() as f64 - 1.0;
            let (a, b) = (from.clamp(0.0, last), to.clamp(0.0, last));
            open[a as usize..=b as usize]
                .iter()
                .copied()
                .fold(f64::NEG_INFINITY, f64::max)
        };
        let left = strongest(m.left - 1.2 * width, m.left - 0.15 * width);
        let right = strongest(m.right + 0.15 * width, m.right + 1.2 * width);
        let part = |a: f64, b: f64| {
            let at = |f: f64| (m.left + f * width).round() as usize;
            db(view.typical(at(a), at(b)))
        };
        let round = part(0.4, 0.6) - part(0.1, 0.2).max(part(0.8, 0.9))
            > search.round_db.unwrap_or(f64::INFINITY);
        round && left.min(right) > db(m.inside) - 3.0
    };
    let mut out: Vec<Signal> = found
        .iter()
        .filter(|m| !is_ghost(m) && !is_band(m) && !is_piece(m))
        .map(|m| {
            let width = (m.right - m.left) * step;
            Signal {
                centre_mhz: round(s.center_mhz + centre(m) * step / 1e6, 6),
                occupied_mhz: round(width / 1e6, 6),
                level_db: round(db(m.inside) - db(m.outside), 1),
                candidates: candidates(width, 2.0 * step, search),
            }
        })
        .collect();
    out.sort_by(|a, b| b.level_db.total_cmp(&a.level_db));
    out
}

fn round(v: f64, digits: i32) -> f64 {
    let k = 10f64.powi(digits);
    (v * k).round() / k
}

/// Finds signals in the radio samples: a spectrum of its own, with bins of 600 Hz or less,
/// averaged over a fixed number of samples (not over time, so a recording always gives the same).
pub struct SignalFinder {
    analyzer: SpectrumAnalyzer,
    usable_mhz: f64,
    /// Samples averaged for one result.
    period: usize,
    fed: usize,
    /// One FFT in this many is taken.
    share: usize,
    /// For the very narrow channels.
    fine: Option<(SpectrumAnalyzer, f64)>,
}

impl SignalFinder {
    /// `usable_mhz`: see [`detect`]. Every sample is used, and there is a result every 0.25 s.
    pub fn new(rate_hz: f64, center_mhz: f64, usable_mhz: f64) -> Self {
        Self::with_share(rate_hz, center_mhz, usable_mhz, 1)
    }

    /// The same from one FFT in four, over 1 s: beside a running demodulator.
    pub(crate) fn sparse(rate_hz: f64, center_mhz: f64, usable_mhz: f64) -> Self {
        Self::with_share(rate_hz, center_mhz, usable_mhz, 4)
    }

    fn with_share(rate_hz: f64, center_mhz: f64, usable_mhz: f64, share: usize) -> Self {
        let n = ((rate_hz / 600.0) as usize).max(64).next_power_of_two();
        Self {
            analyzer: SpectrumAnalyzer::with_frames(n, share * n, rate_hz, center_mhz, 0.0, 0.0),
            usable_mhz,
            period: (0.25 * share as f64 * rate_hz) as usize,
            fed: 0,
            share,
            fine: None,
        }
    }

    /// Looks for the very narrow channels ([`VERY_NARROW_MHZ`]) too, only on `freq_mhz` (up to
    /// 14 ppm off, 5 kHz at least).
    pub fn near(mut self, freq_mhz: f64) -> Self {
        let (rate_hz, center_mhz) = self.analyzer.band();
        let n = ((rate_hz / FINE_BIN_HZ) as usize)
            .max(64)
            .next_power_of_two();
        let a = SpectrumAnalyzer::with_frames(n, self.share * n, rate_hz, center_mhz, 0.0, 0.0);
        let reach = very_narrow_off_mhz(freq_mhz) + FINE_MARGIN_MHZ;
        let a = a.showing(freq_mhz - reach, freq_mhz + reach);
        self.fine = Some((a, freq_mhz));
        self
    }

    /// Samples per result.
    pub fn period(&self) -> usize {
        self.period
    }

    /// Signed 8-bit interleaved I/Q. Returns the signals when a period is complete (the last
    /// one, if `iq` completes several).
    pub fn feed_i8(&mut self, iq: &[i8]) -> Option<Vec<Signal>> {
        let mut found = None;
        let mut rest = iq;
        while !rest.is_empty() {
            let (now, later) = rest.split_at(rest.len().min(2 * (self.period - self.fed)));
            self.analyzer.feed_i8(now);
            if let Some((f, _)) = self.fine.as_mut() {
                f.feed_i8(now);
            }
            found = self.advance(now.len().div_ceil(2)).or(found);
            rest = later;
        }
        found
    }

    /// Complex samples, 1.0 = full scale.
    pub fn feed_f32(&mut self, x: &[Complex32]) -> Option<Vec<Signal>> {
        let mut found = None;
        let mut rest = x;
        while !rest.is_empty() {
            let (now, later) = rest.split_at(rest.len().min(self.period - self.fed));
            self.analyzer.feed_f32(now);
            if let Some((f, _)) = self.fine.as_mut() {
                f.feed_f32(now);
            }
            found = self.advance(now.len()).or(found);
            rest = later;
        }
        found
    }

    fn advance(&mut self, samples: usize) -> Option<Vec<Signal>> {
        self.fed += samples;
        if self.fed < self.period {
            return None;
        }
        self.fed = 0;
        self.result()
    }

    /// The signals in an unfinished period, when it is long enough to tell (at the end of the
    /// input).
    pub fn finish(&mut self) -> Option<Vec<Signal>> {
        self.fed = 0;
        if self.analyzer.frames() < 30 {
            return None;
        }
        self.result()
    }

    fn result(&mut self) -> Option<Vec<Signal>> {
        let mut found = self.analyzer.take().map(|s| detect(&s, self.usable_mhz))?;
        // (fewer: the end of the input)
        let fine = self.fine.as_mut().filter(|(f, _)| f.frames() >= 12);
        if let Some((s, freq_mhz)) = fine.and_then(|(f, at)| Some((f.take()?, *at))) {
            let usable_mhz = s.span_mhz;
            let mut all = detect_as(&s, usable_mhz, &FINE);
            let finest = detect_as(&s, usable_mhz, &FINEST);
            let apart = |n: &Signal| !all.iter().any(|f| overlap(f, n));
            let finest: Vec<Signal> = finest.into_iter().filter(apart).collect();
            all.extend(finest);
            let new: Vec<Signal> = all
                .into_iter()
                .filter(|n| (n.centre_mhz - freq_mhz).abs() <= very_narrow_off_mhz(freq_mhz))
                // a stretch of a wider signal is not one
                .filter(|n| !found.iter().any(|f| overlap(f, n)))
                .collect();
            found.extend(new);
            found.sort_by(|a, b| b.level_db.total_cmp(&a.level_db));
        }
        Some(found)
    }
}

fn overlap(a: &Signal, b: &Signal) -> bool {
    (a.centre_mhz - b.centre_mhz).abs() < (a.occupied_mhz + b.occupied_mhz) / 2.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_fit_their_bandwidths() {
        let of = |hz: f64| -> Vec<f64> {
            candidates(hz, 0.0, &USUAL)
                .iter()
                .map(|c| c.bandwidth_mhz)
                .collect()
        };
        for &bw in NARROW_MHZ.iter().chain(&BANDWIDTHS_MHZ) {
            assert_eq!(of(occupied_hz(bw))[0], bw);
        }
        for bw in VERY_NARROW_MHZ {
            assert!(of(occupied_hz(bw)).is_empty());
            let search = if bw < 0.01 { &FINEST } else { &FINE };
            let c = candidates(occupied_hz(bw), 300.0, search);
            assert_eq!((c.len(), c[0].bandwidth_mhz), (1, bw));
        }
        // the measured widths
        assert!((occupied_hz(1.7) - 1.536e6).abs() < 1e3);
        assert!((occupied_hz(2.0) - 1.902e6).abs() < 1e3);
        assert!((occupied_hz(0.333) - 0.951e6 / 3.0).abs() < 1e3);
        assert!((occupied_hz(0.667) - 0.951e6 / 1.5).abs() < 1e3);
        // between two of them: both, the nearer first
        assert_eq!(of(1.47e6), [1.5, 1.7]);
        assert_eq!(of(1.50e6), [1.7, 1.5]);
        assert!(of(0.8e6).is_empty() && of(20e3).is_empty() && of(9e6).is_empty());
    }

    #[test]
    fn running_extremes() {
        let x = [3.0, 1.0, 4.0, 1.0, 5.0, 9.0, 2.0];
        assert_eq!(
            running(&x, 3, |a, b| a > b),
            [3.0, 4.0, 4.0, 5.0, 9.0, 9.0, 9.0]
        );
        assert_eq!(
            running(&x, 3, |a, b| a < b),
            [1.0, 1.0, 1.0, 1.0, 1.0, 2.0, 2.0]
        );
        assert_eq!(running(&x, 1, |a, b| a < b), x);
    }

    /// `n` bins of 1 kHz with noise at -60 dB, and the level each bin adds to that.
    fn spectrum(n: usize, level: impl Fn(f64) -> f64) -> Spectrum {
        let mut s = 1u32;
        Spectrum {
            center_mhz: 100.0,
            span_mhz: n as f64 / 1e3,
            bins_db: (0..n)
                .map(|i| {
                    s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let ripple = f64::from(s >> 16) / 65536.0 - 0.5;
                    (level(i as f64 - n as f64 / 2.0) - 60.0 + ripple) as f32
                })
                .collect(),
            ..Spectrum::default()
        }
    }

    /// The noise as the baseband filter shapes it is a 5.7 MHz wide block, like a 6 MHz channel.
    #[test]
    fn the_radios_own_filter_is_not_a_signal() {
        let s = spectrum(9143, |k| if k.abs() < 2850.0 { 0.0 } else { -12.0 });
        assert!(detect(&s, 5.6).is_empty());
        assert_eq!(detect(&s, 9.0).len(), 1, "why the usable width matters");
    }

    /// The noise of an empty channel as a HackRF Pro gives it at 9.14 Msps (its baseband filter
    /// wide open): flat to 0.75 of half the rate, 2.7 dB down at the ends.
    #[test]
    fn the_roll_off_at_the_ends_of_the_band_is_not_a_signal() {
        let roll_off = |k: f64| {
            let x = ((k.abs() / 4571.5 - 0.75) / 0.25).clamp(0.0, 1.0);
            -2.7 * x * x * (3.0 - 2.0 * x)
        };
        for depth in [1.0, 1.3, 1.6] {
            let r = detect(&spectrum(9143, |k| depth * roll_off(k)), 14.0);
            assert!(r.is_empty(), "{depth}: {r:?}");
        }
        // an 8 MHz channel there is still found
        let s = spectrum(9143, |k| {
            roll_off(k) + if k.abs() < 3804.0 { 10.0 } else { 0.0 }
        });
        assert_eq!(detect(&s, 14.0).len(), 1);
    }

    /// Neither slopes and humps nor blocks of another width.
    #[test]
    fn other_shapes_are_not_signals() {
        let shapes: [fn(f64) -> f64; 5] = [
            |k| 20.0 * (-(k / 900.0).powi(2)).exp(),
            |k| (20.0 - k.abs() / 60.0).max(0.0),
            |k| if k > 0.0 { 15.0 } else { 0.0 },
            |k| if k.abs() < 400.0 { 15.0 } else { 0.0 },
            // a comb of carriers over 1.9 MHz
            |k| {
                if k.abs() < 951.0 && k as i64 % 50 == 0 {
                    30.0
                } else {
                    0.0
                }
            },
        ];
        for (i, f) in shapes.iter().enumerate() {
            let r = detect(&spectrum(9143, f), 9.0);
            assert!(r.is_empty(), "shape {i}: {r:?}");
        }
    }

    /// A channel 12 dB down at one end with a carrier on it, by multipath, fills most of the
    /// span; with 8 MHz of 9.1 there is no noise floor to speak of.
    #[test]
    fn a_sloping_channel_that_nearly_fills_the_span() {
        let s = spectrum(9143, |k| match k {
            k if k.abs() > 3804.0 => 0.0,
            k if (k - 700.0).abs() < 2.0 => 45.0,
            k => 20.0 + k / 634.0,
        });
        let r = detect(&s, 9.0);
        assert_eq!(r.len(), 1, "{r:?}");
        assert_eq!(r[0].candidates[0].bandwidth_mhz, 8.0);
        assert!((r[0].centre_mhz - 100.0).abs() < 0.01);
    }

    /// The range docs/CLI.md gives for an 8 MHz channel in the scan: 1 MHz below the frequency
    /// asked for to 4.5 MHz above, with the radio 1.75 MHz above it.
    #[test]
    fn the_widest_channel_across_the_scan() {
        for from_freq in [-1000.0, 0.0, 4500.0] {
            let at = from_freq - 1750.0;
            let s = spectrum(18_286, |k| if (k - at).abs() < 3804.0 { 15.0 } else { 0.0 });
            let r = detect(&s, 14.0);
            assert_eq!(r.len(), 1, "{from_freq}: {r:?}");
            assert_eq!(r[0].candidates[0].bandwidth_mhz, 8.0);
            assert!((r[0].centre_mhz - 100.0 - at / 1e3).abs() < 0.01);
        }
    }

    /// The published spectrum is enough for wide channels.
    #[test]
    fn a_coarse_spectrum() {
        let s = spectrum(1024, |k| if (k + 200.0).abs() < 106.5 { 20.0 } else { 0.0 });
        let s = Spectrum {
            span_mhz: 64.0 / 7.0,
            ..s
        };
        let r = detect(&s, 9.0);
        assert_eq!(r.len(), 1, "{r:?}");
        assert_eq!(r[0].candidates[0].bandwidth_mhz, 2.0);
        assert!(detect(&Spectrum::default(), 9.0).is_empty());
    }

    #[test]
    fn values_that_are_no_numbers() {
        let mut s = spectrum(9143, |k| if k.abs() < 951.0 { 20.0 } else { 0.0 });
        for (i, v) in [
            (100, f32::NAN),
            (4000, f32::INFINITY),
            (8000, f32::NEG_INFINITY),
        ] {
            s.bins_db[i] = v;
        }
        assert_eq!(detect(&s, 9.0).len(), 1);
        s.bins_db.fill(f32::INFINITY);
        assert!(detect(&s, 9.0).is_empty());
        let mut f = SignalFinder::new(1e6, 100.0, 1.0);
        let x = vec![Complex32::new(f32::INFINITY, f32::NAN); f.period()];
        assert_eq!(f.feed_f32(&x), Some(Vec::new()));
    }

    #[test]
    fn a_result_does_not_depend_on_the_buffers() {
        let iq: Vec<i8> = (0..2_000_000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 27) as i8 - 16)
            .collect();
        let mut a = SignalFinder::new(1e6, 100.0, 1.0);
        let mut b = SignalFinder::new(1e6, 100.0, 1.0);
        let whole: usize = iq
            .chunks(2 * a.period())
            .filter_map(|p| a.feed_i8(p))
            .count();
        let small: usize = iq.chunks(4098).filter_map(|p| b.feed_i8(p)).count();
        assert_eq!((whole, small), (4, 4));
    }
}
