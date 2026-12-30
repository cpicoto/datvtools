// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! Composite video (the discriminator's output, in MHz) -> pictures in 4:2:0.
//!
//! Everything is measured against the sync pulses: their period gives the line standard, the side
//! they are on the polarity, and their height the scale. So neither the deviation of the
//! transmitter nor a tuning error matters.
//!
//! Each line is sampled again at 13.5 MHz, locked to the line (858 or 864 samples, ITU-R BT.601),
//! and the colour is decoded a field at a time against the bursts of the lines around.

use std::collections::VecDeque;

use crate::dsp::{dot, low_pass, sinc_window, symmetric_fir, Tape};
use crate::RATE_HZ;

const US: f64 = RATE_HZ / 1e6;
/// Samples looked at to find the line sync.
const SEARCH: usize = (60_000.0 * US) as usize;
/// The two running means over the sync signal, half a microsecond each, and their delay.
const MEAN: usize = 10;
const MEAN_DELAY: usize = MEAN - 1;
/// The filter that samples a line again: taps, and steps between two input samples.
const TAPS: usize = 64;
const STEPS: usize = 128;
/// Picture samples per line, and the chroma filter's length.
pub const WIDTH: usize = 720;
const CHROMA_TAPS: usize = 25;
/// Lines kept behind the newest: more than a field.
const KEEP_LINES: usize = 400;

/// Line standard of the received picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum System {
    /// 525 lines, 59.94 fields a second, NTSC colour.
    Ntsc,
    /// 625 lines, 50 fields a second, PAL colour.
    Pal,
}

impl System {
    pub fn line_us(self) -> f64 {
        match self {
            System::Ntsc => 1001.0 / 15.75,
            System::Pal => 64.0,
        }
    }
    /// Lines of a frame.
    pub fn lines(self) -> u64 {
        match self {
            System::Ntsc => 525,
            System::Pal => 625,
        }
    }
    /// Picture lines of a frame.
    pub fn height(self) -> usize {
        match self {
            System::Ntsc => 480,
            System::Pal => 576,
        }
    }
    pub fn frame_hz(self) -> f64 {
        match self {
            System::Ntsc => 30e3 / 1001.0,
            System::Pal => 25.0,
        }
    }
    /// 13.5 MHz samples in a line.
    fn samples(self) -> usize {
        match self {
            System::Ntsc => 858,
            System::Pal => 864,
        }
    }
    /// The first picture sample after the sync edge.
    fn left(self) -> usize {
        match self {
            System::Ntsc => 122,
            System::Pal => 132,
        }
    }
    /// The first picture line after the line in which the vertical sync starts.
    fn first_line(self) -> u64 {
        match self {
            System::Ntsc => 19,
            System::Pal => 22,
        }
    }
    /// Colour subcarrier periods in a line.
    fn colour_cycles(self) -> f64 {
        match self {
            System::Ntsc => 227.5,
            System::Pal => 283.7516,
        }
    }
    /// Samples of the colour burst at its full height.
    fn burst(self) -> std::ops::Range<usize> {
        match self {
            System::Ntsc => 75..102,
            System::Pal => 78..104,
        }
    }
    /// Sync height over the whole signal (1 V).
    pub fn sync_share(self) -> f64 {
        match self {
            System::Ntsc => 40.0 / 140.0,
            System::Pal => 0.3,
        }
    }
    /// Black, and white above black, in sync heights over the blanking level.
    fn black_white(self) -> (f32, f32) {
        match self {
            System::Ntsc => (7.5 / 40.0, 92.5 / 40.0),
            System::Pal => (0.0, 0.7 / 0.3),
        }
    }
}

/// An interlaced picture, top field first, 4:2:0.
#[derive(Debug, Clone)]
pub struct Frame {
    pub system: System,
    /// When its first line was sent, in input samples since the start.
    pub at: f64,
    pub y: Vec<u8>,
    pub cb: Vec<u8>,
    pub cr: Vec<u8>,
}

/// What is known of the signal.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct VideoStatus {
    pub system: Option<System>,
    pub inverted: bool,
    pub colour: bool,
    /// Sync tip to peak white, MHz.
    pub deviation_mhz: f64,
    /// Middle of the video signal over the frequency tuned to, MHz.
    pub centre_mhz: f64,
    /// Peak white over the noise in the sync tips, dB.
    pub snr_db: f64,
    /// Times the line sync was found.
    pub locks: u64,
}

/// One line as the line lock saw it.
#[derive(Clone, Copy)]
struct Line {
    /// Its sync edge, and the length of a line (input samples).
    at: f64,
    period: f64,
    /// Blanking level after the burst.
    blank: f32,
    tip: f32,
}

struct Lock {
    system: System,
    /// +1, or -1 for a signal with its sync at the high frequency.
    sign: f32,
    at: f64,
    period: f64,
    tip: f32,
    blank: f32,
    /// Share of lines with a sync edge where it belongs.
    quality: f32,
    lines: VecDeque<Line>,
    /// Number of `lines[0]`.
    first: u64,
    /// For each half line, whether it is a broad pulse, `halves[0]` belonging to `first`.
    halves: VecDeque<bool>,
    /// Half line where the last vertical sync started.
    vertical: Option<u64>,
    missed: u32,
    /// Fields waiting for their last line: the first picture line, and whether it is the top one.
    fields: VecDeque<(u64, bool)>,
}

pub struct VideoDecoder {
    raw: Tape,
    smooth: Tape,
    /// The two running sums, and the last `MEAN` inputs of each, before the block being worked on.
    sums: [f64; 2],
    history: [Vec<f32>; 2],
    search_from: u64,
    lock: Option<Box<Lock>>,
    resample: Vec<Vec<f32>>,
    /// Upper edge of the picture (MHz) the filter was made for.
    edge_mhz: f64,
    colour: Colour,
    /// The lines of a field, sampled again.
    samples: Vec<f32>,
    top: Option<Field>,
    status: VideoStatus,
    /// Input sample at which the last picture was finished.
    last_frame: Option<u64>,
}

/// A decoded field: luma lines, and chroma lines of half the width.
struct Field {
    at: f64,
    y: Vec<u8>,
    cb: Vec<f32>,
    cr: Vec<f32>,
}

impl Default for VideoDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoDecoder {
    pub fn new() -> Self {
        let mut v = Self {
            raw: Tape::default(),
            smooth: Tape::default(),
            sums: [0.0; 2],
            history: [vec![0.0; MEAN], vec![0.0; MEAN]],
            search_from: 0,
            lock: None,
            resample: Vec::new(),
            edge_mhz: 0.0,
            colour: Colour::new(),
            samples: Vec::new(),
            top: None,
            status: VideoStatus::default(),
            last_frame: None,
        };
        v.set_sound(None);
        v
    }

    /// Keeps the sound subcarrier (MHz) out of the picture.
    pub fn set_sound(&mut self, subcarrier: Option<f64>) {
        // the picture ends 0.55 MHz below the sound, at 5.3 MHz at most
        let edge = subcarrier.map_or(5.3, |f| (f - 0.55).clamp(3.0, 5.3));
        if edge == self.edge_mhz {
            return;
        }
        self.edge_mhz = edge;
        // the -6 dB point; the filter needs about 0.75 MHz from there down to -60 dB
        let cutoff = edge / US;
        let half = TAPS as f64 / 2.0;
        self.resample = (0..=STEPS)
            .map(|k| {
                let h: Vec<f64> = (0..TAPS)
                    .map(|i| {
                        let x = i as f64 - (half - 1.0) - k as f64 / STEPS as f64;
                        sinc_window(x, half, cutoff)
                    })
                    .collect();
                let sum: f64 = h.iter().sum();
                h.into_iter().map(|v| (v / sum) as f32).collect()
            })
            .collect();
    }

    pub fn status(&self) -> VideoStatus {
        self.status
    }

    /// Pictures are coming out: the last one ended less than 0.3 s ago.
    pub fn running(&self) -> bool {
        self.lock.is_some()
            && self
                .last_frame
                .is_some_and(|f| (self.raw.end().saturating_sub(f)) as f64 <= 0.3 * RATE_HZ)
    }

    /// Takes the discriminator's output, appends the finished pictures to `out`.
    pub fn feed(&mut self, x: &[f32], out: &mut Vec<Frame>) {
        self.smooth(x);
        self.raw.data.extend_from_slice(x);
        loop {
            if self.lock.is_none() && !self.search() {
                break;
            }
            let Some(mut lock) = self.lock.take() else {
                continue;
            };
            let more = self.track(&mut lock, out);
            if lock.quality < 0.2 {
                // lost: look again from here
                self.search_from = lock.at.max(0.0) as u64;
                self.top = None;
                self.status = VideoStatus {
                    locks: self.status.locks,
                    ..VideoStatus::default()
                };
                continue;
            }
            self.lock = Some(lock);
            if !more {
                break;
            }
        }
        let needed = match &self.lock {
            Some(l) => l.lines.front().map_or(l.at, |f| f.at).max(200.0) as u64 - 200,
            None => self.search_from,
        };
        self.raw.forget(needed);
        self.smooth.forget(needed);
    }

    /// Two running means of the input, moved back by their delay.
    fn smooth(&mut self, x: &[f32]) {
        let skip = MEAN_DELAY.saturating_sub(self.raw.end() as usize);
        let [first, second] = &mut self.history;
        first.extend(x.iter().map(|v| if v.is_finite() { *v } else { 0.0 }));
        running_mean(first, &mut self.sums[0], second);
        let from = self.smooth.data.len();
        running_mean(second, &mut self.sums[1], &mut self.smooth.data);
        let skip = skip.min(self.smooth.data.len() - from);
        self.smooth.data.drain(from..from + skip);
    }

    /// Looks for line sync in the next stretch. False when there is not enough input yet.
    fn search(&mut self) -> bool {
        let s = self.smooth.get(self.search_from as i64, SEARCH);
        if s.is_empty() {
            return false;
        }
        let best = [1.0f32, -1.0]
            .into_iter()
            .filter_map(|sign| find_sync(s, sign))
            .max_by(|a, b| a.score.total_cmp(&b.score));
        let Some(f) = best else {
            self.search_from += SEARCH as u64 / 2;
            return true;
        };
        self.status.locks += 1;
        self.lock = Some(Box::new(Lock {
            system: f.system,
            sign: f.sign,
            at: self.search_from as f64 + f.at,
            period: f.period,
            tip: f.tip,
            blank: f.blank,
            quality: 1.0,
            lines: VecDeque::new(),
            first: 0,
            halves: VecDeque::new(),
            vertical: None,
            missed: 0,
            fields: VecDeque::new(),
        }));
        self.colour.reset();
        true
    }

    /// Follows the next line. False when it is not all there yet.
    fn track(&mut self, l: &mut Lock, out: &mut Vec<Frame>) -> bool {
        const REACH: usize = (2.0 * US) as usize;
        let n = l.period as usize + 200;
        let from = l.at.floor() as i64 - 100;
        let s = self.smooth.get(from, n);
        let d = self.raw.get(from, n);
        if s.is_empty() || d.is_empty() {
            // a start right at the beginning of the input
            if from < self.raw.base as i64 {
                l.at += l.period;
                return true;
            }
            return false;
        }
        let slice = (l.tip + l.blank) / 2.0;
        let low = |v: f32| v * l.sign < slice;
        // the sync edge nearest to where it should be
        let expected = l.at - from as f64;
        let e = expected as usize;
        let mut edge: Option<f64> = None;
        for i in e - REACH..e + REACH {
            if !low(s[i]) && low(s[i + 1]) {
                let (a, b) = (s[i] * l.sign, s[i + 1] * l.sign);
                let x = i as f64 + f64::from((a - slice) / (a - b));
                let after = &s[i + 16..i + 36];
                let is_pulse = after.iter().filter(|v| low(**v)).count() > 15;
                if is_pulse && edge.is_none_or(|o| (x - expected).abs() < (o - expected).abs()) {
                    edge = Some(x);
                }
            }
        }
        let hit = edge.is_some();
        l.quality += 0.01 * (f32::from(u8::from(hit)) - l.quality);
        let mut at = l.at;
        if let Some(x) = edge {
            let err = x - expected;
            at += 0.15 * err;
            // a line is never more than 0.5 % off its nominal length
            let nominal = l.system.line_us() * US;
            l.period = (l.period + 0.005 * err).clamp(nominal * 0.995, nominal * 1.005);
        }
        let start = (at - from as f64).round() as usize;
        let mean = |a: f64, b: f64| {
            let r = &d[start + (a * US) as usize..start + (b * US) as usize];
            l.sign * r.iter().sum::<f32>() / r.len() as f32
        };
        let half = (l.period / 2.0) as usize;
        let broad = |from: usize| {
            let r = &s[from + 10..from + half - 10];
            r.iter().filter(|v| low(**v)).count() * 2 > r.len()
        };
        let halves = [broad(start), broad(start + half)];
        let (tip, blank) = if halves[0] {
            (l.tip, l.blank)
        } else {
            (mean(1.2, 3.8), mean(5.4, 9.0))
        };
        if hit && !halves[0] {
            l.tip += 0.03 * (tip - l.tip);
            l.blank += 0.03 * (blank - l.blank);
        }
        l.lines.push_back(Line {
            at,
            period: l.period,
            blank,
            tip,
        });
        l.halves.extend(halves);
        l.at = at + l.period;
        if l.lines.len() > KEEP_LINES {
            l.lines.pop_front();
            l.halves.drain(..2);
            l.first += 1;
        }
        let newest = l.first + l.lines.len() as u64 - 1;
        // the half line that now has five known after it
        for i in [2 * newest, 2 * newest + 1] {
            if let Some(i) = i.checked_sub(4) {
                vertical(l, i);
            }
        }
        let count = l.system.height() as u64 / 2;
        while l
            .fields
            .front()
            .is_some_and(|(first, _)| first + count < newest)
        {
            if let Some((first, top)) = l.fields.pop_front() {
                self.field(l, first, top, out);
            }
        }
        true
    }

    /// Samples line `k` again, in sync heights over the blanking level. False when its input is
    /// not there.
    fn sample_line(
        &self,
        lines: &[Line],
        k: usize,
        sign: f32,
        height: f32,
        out: &mut [f32],
    ) -> bool {
        let line = lines[k];
        // the clamp follows slow changes, not each line's noise
        let near = &lines[k.saturating_sub(2)..(k + 3).min(lines.len())];
        let zero = near.iter().map(|v| v.blank).sum::<f32>() / near.len() as f32;
        let from = line.at.floor() as i64 - TAPS as i64;
        let x = self.raw.get(from, line.period as usize + 3 * TAPS);
        if x.is_empty() {
            return false;
        }
        let step = line.period / out.len() as f64;
        let mut p = line.at - from as f64;
        for o in out {
            let i = p as usize;
            let k = ((p - i as f64) * STEPS as f64 + 0.5) as usize;
            let from = i + 1 - TAPS / 2;
            *o = (sign * dot(&x[from..from + TAPS], &self.resample[k]) - zero) / height;
            p += step;
        }
        true
    }

    /// Decodes a field whose lines are all known.
    fn field(&mut self, l: &Lock, first: u64, top: bool, out: &mut Vec<Frame>) {
        let sys = l.system;
        let (w, count) = (sys.samples(), sys.height() / 2);
        // one line more on both sides, for the colour
        let Some(skip) = first.checked_sub(l.first + 1) else {
            return;
        };
        let lines: Vec<Line> = l
            .lines
            .iter()
            .skip(skip as usize)
            .take(count + 2)
            .copied()
            .collect();
        if lines.len() < count + 2 {
            return;
        }
        let mean = |f: fn(&Line) -> f32| lines.iter().map(f).sum::<f32>() / lines.len() as f32;
        let (tip, blank) = (mean(|v| v.tip), mean(|v| v.blank));
        let height = blank - tip;
        if height <= 0.0 {
            return;
        }
        // (kept from field to field: getting this much memory anew takes longer than using it)
        let mut v = std::mem::take(&mut self.samples);
        v.resize(w * lines.len(), 0.0);
        let done = v
            .chunks_exact_mut(w)
            .enumerate()
            .all(|(k, o)| self.sample_line(&lines, k, l.sign, height, o));
        if !done {
            self.samples = v;
            return;
        }
        // noise: what is left in the sync tips
        let noise = v
            .chunks_exact(w)
            .map(|l| {
                let t = &l[16..48];
                let m = t.iter().sum::<f32>() / t.len() as f32;
                t.iter().map(|x| (x - m) * (x - m)).sum::<f32>() / t.len() as f32
            })
            .sum::<f32>()
            / lines.len() as f32;
        let (black, white) = sys.black_white();
        let snr = 10.0 * f64::from((white * white) / noise.max(1e-9)).log10();
        let whole = f64::from(height) / sys.sync_share();
        let st = &mut self.status;
        st.snr_db = if st.system.is_some() {
            0.9 * st.snr_db + 0.1 * snr
        } else {
            snr
        };
        st.system = Some(sys);
        st.inverted = l.sign < 0.0;
        st.deviation_mhz = whole;
        st.centre_mhz = f64::from(l.sign) * (f64::from(tip) + whole / 2.0);
        let chroma = self.colour.decode(sys, &mut v);
        st.colour = chroma;

        let left = sys.left();
        let mut f = Field {
            at: lines[1].at + left as f64 / w as f64 * lines[1].period,
            y: Vec::with_capacity(WIDTH * count),
            cb: Vec::with_capacity(WIDTH / 2 * count),
            cr: Vec::with_capacity(WIDTH / 2 * count),
        };
        for k in 1..=count {
            let line = &v[k * w + left..][..WIDTH];
            f.y.extend(
                line.iter()
                    .map(|v| level(16.0 + 219.0 * (v - black) / white)),
            );
            // a chroma sample every other luma sample, on its place
            let (u, v) = (&self.colour.u[k * w..], &self.colour.v[k * w..]);
            let at = |c: &[f32], j: usize| {
                0.25 * (c[left + j - 1] + 2.0 * c[left + j] + c[left + j + 1]) / white
            };
            // 224 / 1.772 / 0.4921 and 224 / 1.402 / 0.8773
            f.cb.extend((0..WIDTH).step_by(2).map(|j| 256.87 * at(u, j)));
            f.cr.extend((0..WIDTH).step_by(2).map(|j| 182.12 * at(v, j)));
        }
        self.samples = v;
        self.last_frame = Some(self.raw.end());
        match self.top.take() {
            // a source without interlace sends the same field all the time
            Some(t) => out.push(weave(sys, &t, &f)),
            None if top => self.top = Some(f),
            // starting with a bottom field: wait for the next top one
            None => {}
        }
    }
}

/// Decides whether the vertical sync starts at half line `i`.
fn vertical(l: &mut Lock, i: u64) {
    let Some(at) = i.checked_sub(2 * l.first + 5).map(|v| v as usize + 5) else {
        return;
    };
    let broad = |r: std::ops::Range<usize>| r.filter(|&k| l.halves.get(k) == Some(&true)).count();
    let (before, during) = (broad(at - 5..at), broad(at..at + 5));
    let field = l.system.lines();
    let due = l.vertical.is_some_and(|v| v + field == i);
    let clear = during == 5 && before == 0 && l.vertical.is_none_or(|v| i > v + 200);
    if clear || (due && during >= 3) {
        l.missed = 0;
    } else if due {
        l.missed += 1;
        if l.missed > 10 {
            l.vertical = None;
            return;
        }
    } else {
        return;
    }
    l.vertical = Some(i);
    l.fields
        .push_back((i.div_ceil(2) + l.system.first_line(), i.is_multiple_of(2)));
}

fn level(v: f32) -> u8 {
    // (rounding by the library is a call for each sample)
    (v + 0.5).clamp(1.0, 254.0) as u8
}

/// Two fields as one picture. Chroma lines lie a quarter of the way between two luma lines of
/// their field, seen from the nearer one.
fn weave(system: System, top: &Field, bottom: &Field) -> Frame {
    let h = system.height();
    let mut y = Vec::with_capacity(WIDTH * h);
    let (a, b) = (top.y.chunks_exact(WIDTH), bottom.y.chunks_exact(WIDTH));
    for (a, b) in a.zip(b) {
        y.extend_from_slice(a);
        y.extend_from_slice(b);
    }
    let chroma = |a: &[f32], b: &[f32]| {
        let mut o = Vec::with_capacity(WIDTH / 2 * h / 2);
        for (a, b) in a.chunks_exact(WIDTH).zip(b.chunks_exact(WIDTH)) {
            for (f, near) in [(a, 0.75), (b, 0.25)] {
                let (p, q) = f.split_at(WIDTH / 2);
                o.extend(
                    p.iter()
                        .zip(q)
                        .map(|(p, q)| level(128.0 + near * p + (1.0 - near) * q)),
                );
            }
        }
        o
    };
    Frame {
        system,
        at: top.at,
        y,
        cb: chroma(&top.cb, &bottom.cb),
        cr: chroma(&top.cr, &bottom.cr),
    }
}

/// Appends the mean over `MEAN` samples for each new one in `x`, and leaves the last `MEAN` there.
fn running_mean(x: &mut Vec<f32>, sum: &mut f64, out: &mut Vec<f32>) {
    let mut s = *sum;
    out.extend(x.iter().zip(&x[MEAN..]).map(|(old, new)| {
        s += f64::from(*new) - f64::from(*old);
        (s * (1.0 / MEAN as f64)) as f32
    }));
    *sum = s;
    x.drain(..x.len() - MEAN);
}

struct Found {
    system: System,
    sign: f32,
    score: f64,
    at: f64,
    period: f64,
    tip: f32,
    blank: f32,
}

/// Looks for pulses of the right width at the right distance in a stretch of the smoothed input.
fn find_sync(s: &[f32], sign: f32) -> Option<Found> {
    let mut sorted: Vec<f32> = s.iter().step_by(16).map(|v| v * sign).collect();
    sorted.sort_unstable_by(f32::total_cmp);
    // 7 % of the time the signal is at the sync tips, and for as long at the blanking level
    let (tip, blank) = (
        sorted[sorted.len() * 3 / 100],
        sorted[sorted.len() * 13 / 100],
    );
    let slice = (tip + blank) / 2.0;
    let mut edges = Vec::new();
    let mut fell = None;
    let mut last = s[0] * sign;
    for (i, v) in s.iter().enumerate().skip(1) {
        let v = v * sign;
        if last >= slice && v < slice {
            fell = Some(i as f64 - f64::from((slice - v) / (last - v)));
        } else if last < slice && v >= slice {
            if let Some(f) = fell.take() {
                if (3.3 * US..6.2 * US).contains(&(i as f64 - f)) {
                    edges.push(f);
                }
            }
        }
        last = v;
    }
    [System::Ntsc, System::Pal]
        .into_iter()
        .filter_map(|system| {
            let nominal = system.line_us() * US;
            let mut gaps = Vec::new();
            let mut at = None;
            for p in edges.windows(2) {
                let gap = p[1] - p[0];
                if (gap / nominal - 1.0).abs() < 0.0035 {
                    gaps.push(gap);
                    at.get_or_insert(p[0]);
                } else if gaps.len() < 4 {
                    // too few to be sure that the first is no accident
                    gaps.clear();
                    at = None;
                }
            }
            let score = gaps.len() as f64 / (s.len() as f64 / nominal);
            gaps.sort_unstable_by(f64::total_cmp);
            (score > 0.4).then(|| Found {
                system,
                sign,
                score,
                at: at.unwrap_or(0.0),
                period: gaps[gaps.len() / 2],
                tip,
                blank,
            })
        })
        .max_by(|a, b| a.score.total_cmp(&b.score))
}

/// The colour decoder. Works on whole fields, in units of the sync height.
struct Colour {
    /// First half of the chroma filter, with its middle.
    half: Vec<f32>,
    /// Colour differences of the last field, as long as its lines.
    u: Vec<f32>,
    v: Vec<f32>,
    /// The same before the mean over three lines.
    single: [Vec<f32>; 2],
    on: bool,
    /// Burst height (0.5 as sent), smoothed over fields.
    burst: f32,
}

impl Colour {
    fn new() -> Self {
        // +-1.2 MHz at 13.5 MHz
        let h = low_pass(CHROMA_TAPS, 1.2 / 13.5);
        Self {
            half: h[..=CHROMA_TAPS / 2].iter().map(|&v| v as f32).collect(),
            u: Vec::new(),
            v: Vec::new(),
            single: Default::default(),
            on: false,
            burst: 0.0,
        }
    }

    fn reset(&mut self) {
        self.on = false;
        self.burst = 0.0;
    }

    /// Decodes the lines in `x` into `u` and `v` and takes the colour out of `x`. False, and
    /// `x` as it was, for a picture without colour.
    fn decode(&mut self, sys: System, x: &mut [f32]) -> bool {
        let w = sys.samples();
        let n = x.len() / w;
        self.u.resize(x.len(), 0.0);
        self.v.resize(x.len(), 0.0);
        // the subcarrier's phase at each sample, and what a line adds
        let turn = std::f64::consts::TAU;
        let osc: Vec<(f32, f32)> = (0..w)
            .map(|j| {
                let p = turn * (sys.colour_cycles() * j as f64 / w as f64).fract();
                (p.cos() as f32, p.sin() as f32)
            })
            .collect();
        let line_phase = |k: usize| {
            let p = turn * (sys.colour_cycles() * k as f64).fract();
            (p.cos() as f32, p.sin() as f32)
        };
        // the bursts, each against the subcarrier running through the field
        let gate = sys.burst();
        // (weighted, so that it does not matter where in a period they are cut)
        let window: Vec<f32> = (0..gate.len())
            .map(|i| {
                let x = (i as f64 + 0.5) / gate.len() as f64;
                ((1.0 - (turn * x).cos()) / gate.len() as f64) as f32
            })
            .collect();
        let bursts: Vec<C> = x
            .chunks_exact(w)
            .enumerate()
            .map(|(k, l)| {
                let l = &l[gate.clone()];
                let mean = l.iter().zip(&window).map(|(v, w)| v * w).sum::<f32>();
                let mut b = (0.0, 0.0);
                for ((v, w), o) in l.iter().zip(&window).zip(&osc[gate.clone()]) {
                    b.0 += w * (v - mean) * o.0;
                    b.1 -= w * (v - mean) * o.1;
                }
                let g = 2.0;
                mul((b.0 * g, b.1 * g), conj(line_phase(k)))
            })
            .collect();
        // Their mean over nine lines points to -U, in PAL too, where they swing 45 degrees to
        // both sides of it.
        let axis: Vec<C> = (0..n)
            .map(|k| {
                let near = &bursts[k.saturating_sub(4)..(k + 5).min(n)];
                let s = near.iter().fold((0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1));
                // (an odd number of swinging bursts leans to one side: take pairs)
                let s = if sys == System::Pal {
                    let ends = [near[0], near[near.len() - 1]];
                    if near.len() % 2 == 1 {
                        let e = ends
                            .iter()
                            .fold((0.0, 0.0), |a, b| (a.0 + b.0 / 2.0, a.1 + b.1 / 2.0));
                        let m = near.len() as f32 / (near.len() - 1) as f32;
                        ((s.0 - e.0) * m, (s.1 - e.1) * m)
                    } else {
                        s
                    }
                } else {
                    s
                };
                (s.0 / near.len() as f32, s.1 / near.len() as f32)
            })
            .collect();
        let size = |v: &[C]| v.iter().map(|c| c.0.hypot(c.1)).sum::<f32>() / n as f32;
        let swing = if sys == System::Pal {
            std::f32::consts::FRAC_1_SQRT_2
        } else {
            1.0
        };
        let height = size(&axis) / swing;
        let steady = height / size(&bursts).max(1e-9);
        self.burst = if self.burst == 0.0 {
            height
        } else {
            0.8 * self.burst + 0.2 * height
        };
        let limit = if self.on { (0.03, 0.4) } else { (0.06, 0.6) };
        self.on = self.burst > limit.0 && steady > limit.1;
        if !self.on {
            self.u.fill(0.0);
            self.v.fill(0.0);
            return false;
        }
        // the cable and the transmitter weaken the colour and its burst alike
        let gain = (0.5 / self.burst).clamp(0.3, 4.0);

        // PAL: the lines whose burst is behind the mean are sent with +V, the others with -V
        let mut vote = 0.0;
        for (k, (b, a)) in bursts.iter().zip(&axis).enumerate() {
            let side = mul(*b, conj(*a)).1;
            vote += if k % 2 == 0 { side } else { -side };
        }
        let flip = |k: usize| sys == System::Pal && (k.is_multiple_of(2) == (vote > 0.0));

        let reach = CHROMA_TAPS / 2;
        let from = sys.left() - 8;
        let to = (sys.left() + WIDTH + 8).min(w - reach);
        // turns the filtered product of line k to (U, V): -axis is U
        let turned: Vec<C> = (0..n)
            .map(|k| {
                let a = axis[k];
                let r = a.0.hypot(a.1).max(1e-9);
                mul((-a.0 / r, -a.1 / r), line_phase(k))
            })
            .collect();
        let (mut re, mut im) = (vec![0.0f32; w], vec![0.0f32; w]);
        let (mut fre, mut fim) = (vec![0.0f32; to - from], vec![0.0f32; to - from]);
        let [uu, vv] = &mut self.single;
        uu.resize(x.len(), 0.0);
        vv.resize(x.len(), 0.0);
        for (k, l) in x.chunks_exact(w).enumerate() {
            for (((r, i), v), o) in re.iter_mut().zip(im.iter_mut()).zip(l).zip(&osc) {
                *r = 2.0 * v * o.0;
                *i = -2.0 * v * o.1;
            }
            let t = conj(turned[k]);
            let sign = if flip(k) { -1.0 } else { 1.0 };
            symmetric_fir(&self.half, &re[from - reach..], &mut fre);
            symmetric_fir(&self.half, &im[from - reach..], &mut fim);
            let r = k * w + from..k * w + to;
            for (((u, v), re), im) in uu[r.clone()].iter_mut().zip(&mut vv[r]).zip(&fre).zip(&fim) {
                let c = mul((*re, *im), t);
                *u = c.0;
                *v = sign * c.1;
            }
        }
        // Mean over three lines. NTSC: fine luma detail read as colour changes its sign from line
        // to line and goes away. PAL: phase errors do.
        for k in 1..n - 1 {
            let r = |k: usize| k * w + from..k * w + to;
            for (o, i) in [(&mut self.u, &*uu), (&mut self.v, &*vv)] {
                let (a, b, c) = (&i[r(k - 1)], &i[r(k)], &i[r(k + 1)]);
                for (((o, a), b), c) in o[r(k)].iter_mut().zip(a).zip(b).zip(c) {
                    *o = 0.25 * (a + c) + 0.5 * b;
                }
            }
            // what was read as colour is no luma
            let t = turned[k];
            let sign = if flip(k) { -1.0 } else { 1.0 };
            let (u, v) = (&mut self.u[r(k)], &mut self.v[r(k)]);
            for (((x, u), v), o) in x[r(k)].iter_mut().zip(u).zip(v).zip(&osc[from..to]) {
                let c = mul((*u, sign * *v), t);
                *x -= c.0 * o.0 - c.1 * o.1;
                *u *= gain;
                *v *= gain;
            }
        }
        true
    }
}

/// A complex number.
type C = (f32, f32);

#[inline]
fn mul(a: C, b: C) -> C {
    (a.0 * b.0 - a.1 * b.1, a.0 * b.1 + a.1 * b.0)
}

#[inline]
fn conj(a: C) -> C {
    (a.0, -a.1)
}
