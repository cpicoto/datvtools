// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Kristijonas Adomaitis and OnAir contributors
// Rust port for datvrepeater (C) 2026 cpicoto. Based on OnAir by Kristijonas Adomaitis - https://on-air.dev

//! The DVB-T receiver (`core/src/dvbt/dvbt_rx.cpp`): blind FFT-size / guard-interval detection
//! from the cyclic prefix, timing and carrier tracking, integer carrier offset and spectrum
//! inversion from the continual pilots, TPS decoding and frame sync, channel estimation from the
//! scattered pilots (time-averaged grid, delay-window interpolation), equalisation and the
//! channel decoder.
//!
//! Input: complex baseband at the channel's native OFDM rate ([`native_rate_hz`]), already
//! centred on the channel. The front end ([`crate::frontend`]) does the tuning offset, DC
//! removal and the decimation from the radio's rate.
//!
//! Left out of the port (see the crate README): the resynchronisation that keeps the frame
//! position across a few lost samples (the receiver reacquires instead), the FFT window placement
//! under strong echoes, time interpolation of the channel estimate, narrowband-interferer
//! erasure, the sample-clock resampler (the timing loop steps the window instead), the channel
//! locator, telemetry plots and the GPU / pipelined decoder.

use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;

use rustfft::num_complex::{Complex32 as C32, Complex64 as C64};
use rustfft::{Fft, FftPlanner};

use crate::fec::{FecDecoder, FecStats};
use crate::interp::{turns, DelayTool, GridInterpolator};
use crate::params::*;
use crate::tables::*;

const TWO_PI: f64 = std::f64::consts::PI * 2.0;
const ZERO: C32 = C32 { re: 0.0, im: 0.0 };

/// What the receiver has found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RxStatus {
    /// 0 nothing, 1 cyclic prefix found (a DVB-T-like signal), 2 TPS decoded, 3 TS flowing.
    pub detect: u8,
    /// 0 searching, 1 tracking (waiting for TPS), 2 TPS locked and decoding.
    pub state: u8,
    /// FFT mode once found.
    pub mode: Option<u8>,
    /// Guard interval once found.
    pub guard: Option<u8>,
    /// TPS parameters once locked.
    pub params: Option<Params>,
    /// Carrier frequency offset in Hz (relative to the input's centre).
    pub cfo_hz: f64,
    /// SNR of the channel estimate in dB (pilot-based MER).
    pub snr_db: f64,
    /// The spectrum is inverted (I and Q swapped somewhere).
    pub mirrored: bool,
    /// OFDM symbols processed since lock.
    pub symbols: u64,
    /// Seconds since the last good TPS frame check.
    pub sec_since_tps: f64,
    /// Channel decoder counters.
    pub fec: FecStats,
    /// Transport packets delivered.
    pub packets_out: u64,
    /// Times the receiver had to search again.
    pub reacquisitions: u64,
    /// Net TS bit rate of the locked configuration (bit/s).
    pub net_bitrate: f64,
    /// Sample clock correction applied (ppm).
    pub clock_ppm: f64,
}

/// Sample-clock correction (the role of the C++ `ClockCorrector`): once the timing loop has
/// learnt that the radio's clock is off, the samples themselves are resampled, so the carriers of
/// a long (8K) symbol are not spread by the clock error. Windowed-sinc polyphase interpolator.
struct ClockResampler {
    on: bool,
    step: f64,
    pos: f64,
    /// The newest samples, I and Q apart so that the filter vectorises.
    hist: [Vec<f32>; 2],
    /// Positions of the samples to make, kept for its memory.
    at: Vec<f64>,
    /// One filter for each of `CR_PH + 1` delays of 0 to 1 sample.
    taps: Vec<[f32; CR_T]>,
}

/// The filter between two of the table's. Not inlined, nor is `dot`: inside the loop over the
/// samples the compiler did not vectorise them, which made them three times slower.
#[inline(never)]
fn between(t0: &[f32; CR_T], t1: &[f32; CR_T], a: f32) -> [f32; CR_T] {
    let mut h = [0f32; CR_T];
    for t in 0..CR_T {
        h[t] = t0[t] + a * (t1[t] - t0[t]);
    }
    h
}

/// Eight running sums, for the vectorisation.
#[inline(never)]
fn dot(x: &[f32], h: &[f32; CR_T]) -> f32 {
    let mut sum = [0f32; 8];
    for (x, h) in x.chunks_exact(8).zip(h.chunks_exact(8)) {
        for i in 0..8 {
            sum[i] += x[i] * h[i];
        }
    }
    sum.iter().sum()
}

const CR_T: usize = 32;
const CR_PH: usize = 128;
/// Threads that share the samples of a long input (the caller's included).
const CR_THREADS: usize = 4;

impl ClockResampler {
    fn new() -> Self {
        let beta = 7.0f64;
        let i0 = |x: f64| {
            let (mut s, mut t) = (1.0f64, 1.0f64);
            for k in 1..50 {
                t *= x * x / 4.0 / (k * k) as f64;
                s += t;
            }
            s
        };
        let mut taps = vec![[0f32; CR_T]; CR_PH + 1];
        for (ph, taps) in taps.iter_mut().enumerate() {
            let frac = ph as f64 / CR_PH as f64;
            let mut row = [0f64; CR_T];
            for (t, r) in row.iter_mut().enumerate() {
                // tap t multiplies sample idx - CR_T/2 + 1 + t; the output sits at idx + frac
                let x = (t as f64 - (CR_T / 2 - 1) as f64) - frac;
                let fc = 0.5;
                let sinc = if x.abs() < 1e-12 {
                    2.0 * fc
                } else {
                    (2.0 * std::f64::consts::PI * fc * x).sin() / (std::f64::consts::PI * x)
                };
                let w = x / (CR_T as f64 / 2.0);
                *r = if w.abs() >= 1.0 {
                    0.0
                } else {
                    sinc * i0(beta * (1.0 - w * w).sqrt()) / i0(beta)
                };
            }
            let sum: f64 = row.iter().sum();
            for t in 0..CR_T {
                taps[t] = (row[t] / sum) as f32;
            }
        }
        Self {
            on: false,
            step: 1.0,
            pos: 0.0,
            hist: Default::default(),
            at: Vec::new(),
            taps,
        }
    }

    fn ppm(&self) -> f64 {
        if self.on {
            (self.step - 1.0) * 1e6
        } else {
            0.0
        }
    }

    /// Starts (seeded with the newest samples already taken) or steers the correction.
    fn adjust(&mut self, rel: f64, recent: &[C32]) {
        if !self.on {
            self.on = true;
            self.step = 1.0;
            let n = recent.len().min(CR_T);
            for h in self.hist.iter_mut() {
                h.clear();
                h.resize(CR_T - n, 0.0);
            }
            self.push(&recent[recent.len() - n..]);
            // the next output is the first new sample
            self.pos = CR_T as f64;
        }
        self.step *= 1.0 + rel;
        self.step = self.step.clamp(1.0 - 300e-6, 1.0 + 300e-6);
    }

    fn push(&mut self, x: &[C32]) {
        self.hist[0].extend(x.iter().map(|v| v.re));
        self.hist[1].extend(x.iter().map(|v| v.im));
    }

    fn process(&mut self, x: &[C32], out: &mut Vec<C32>) {
        self.push(x);
        let have = self.hist[0].len();
        self.at.clear();
        while (self.pos as usize) + CR_T / 2 < have {
            self.at.push(self.pos);
            self.pos += self.step;
        }
        let from = out.len();
        out.resize(from + self.at.len(), ZERO);
        let part = self.at.len().div_ceil(CR_THREADS).max(FEC_THREAD_MIN / 2);
        std::thread::scope(|sc| {
            let mut parts = self.at.chunks(part).zip(out[from..].chunks_mut(part));
            let own = parts.next();
            for (at, out) in parts {
                sc.spawn(|| self.samples_at(at, out));
            }
            if let Some((at, out)) = own {
                self.samples_at(at, out);
            }
        });
        let drop = (self.pos as usize).saturating_sub(CR_T).min(have);
        for h in self.hist.iter_mut() {
            h.drain(..drop);
        }
        self.pos -= drop as f64;
    }

    /// The signal at the positions `at` of the history.
    fn samples_at(&self, at: &[f64], out: &mut [C32]) {
        for (&pos, out) in at.iter().zip(out) {
            let idx = pos as usize; // never negative: truncation is the floor
            let f = (pos - idx as f64) * CR_PH as f64;
            let ph = (f as usize).min(CR_PH - 1);
            let a = (f - ph as f64) as f32;
            let h = between(&self.taps[ph], &self.taps[ph + 1], a);
            let w = idx + 1 - CR_T / 2..idx + 1 + CR_T / 2;
            *out = C32::new(dot(&self.hist[0][w.clone()], &h), dot(&self.hist[1][w], &h));
        }
    }
}

/// Symbols after which a lock without TPS is given up. TPS come at most two frames of 68 symbols
/// after the carrier search of 12 symbols; the rest allows for a weak signal.
const NO_TPS_SYMBOLS: u64 = 12 + 5 * 68;

/// `feed` runs the decoder on a thread of its own from this many samples on: some symbols, so
/// that starting the thread does not cost more than it saves.
const FEC_THREAD_MIN: usize = 16384;

/// What the receiver tells its decoder, in this order.
enum FecJob {
    Configure(Params),
    Reset,
    /// The lock is gone: packets from before do not count as a detected signal any more.
    Lost,
    Symbol {
        cells: Vec<C32>,
        n0: Vec<f32>,
        sym_idx: usize,
    },
}

/// What came out of the decoder.
#[derive(Default)]
struct FecDone {
    ts: Vec<u8>,
    /// There were packets since the lock was last lost.
    packets: bool,
}

impl FecDone {
    fn run(&mut self, fec: &mut FecDecoder, job: FecJob) {
        match job {
            FecJob::Configure(p) => fec.configure(&p),
            FecJob::Reset => fec.reset(),
            FecJob::Lost => self.packets = false,
            FecJob::Symbol { cells, n0, sym_idx } => {
                fec.push_symbol(&cells, &n0, sym_idx);
                let before = self.ts.len();
                fec.take_packets(&mut self.ts);
                self.packets |= self.ts.len() > before;
            }
        }
    }
}

struct Acq {
    count: u32,
    mode: i32,
    gi: i32,
}

/// DVB-T receiver.
pub struct DvbtReceiver {
    fs: f64,
    clk: ClockResampler,
    clk_out: Vec<C32>,
    buf: Vec<C32>,
    base: i64,
    // geometry / state
    state: u8,
    detect: u8,
    mode: u8,
    gi: u8,
    n: usize,
    g: usize,
    k: usize,
    kc: usize,
    sym_start: f64,
    timing_acc: f64,
    timing_drift: f64,
    prev_win: Option<i64>,
    win_shift: i64,
    acc_phi: f64,
    acc_slope: f64,
    eps_frac: f64,
    rho_avg: f64,
    low_run: u32,
    int_shift: i32,
    int_range: i32,
    int_locked: bool,
    int_score: Vec<f64>,
    int_score_m: Vec<f64>,
    mirror: bool,
    int_symbols: u32,
    abs_sym: u64,
    back: usize,
    fft: Option<Arc<dyn Fft<f32>>>,
    fbuf: Vec<C32>,
    prev_raw: Vec<C32>,
    acq: Acq,
    search_samples: u64,
    // TPS / frame sync
    tps_seen: Vec<i8>,
    tps_base: u64,
    prev_tps: Vec<C32>,
    prev_cp: Vec<C32>,
    prev_valid: bool,
    tps_ok: bool,
    prm: Params,
    /// High byte of the cell id, from an even frame, until the odd frame after it.
    cell_id_high: Option<u8>,
    frame_start_abs: u64,
    tps_failures: u32,
    sec_since_tps: f64,
    // channel estimation
    grid: Vec<C32>,
    grid_age: Vec<u8>,
    grid_cnt: Vec<u16>,
    cp_ref: Vec<C32>,
    cp_ref_valid: bool,
    interp: GridInterpolator,
    delay: Option<DelayTool>,
    h: Vec<C32>,
    hw: Vec<C32>,
    y: Vec<C32>,
    yc: Vec<C32>,
    grid_filled: u64,
    sigma2: f64,
    snr_db: f64,
    ce_h1: Vec<C32>,
    ce_h2: Vec<C32>,
    cp_hist: u32,
    ce_stats: u32,
    ce_d1: f64,
    ce_d2: f64,
    ce_alpha: f64,
    ce_delay_known: bool,
    ce_delay_centre: f64,
    ce_delay_half: f64,
    data_idx: [Vec<usize>; 4],
    role_mode: Option<u8>,
    streaming: bool,
    eq: Vec<C32>,
    n0: Vec<f32>,
    // decoder
    fec: FecDecoder,
    /// Hands the decoder's work to its thread, while `feed` runs one.
    fec_jobs: Option<Sender<FecJob>>,
    lp: bool,
    out: Vec<u8>,
    packets_out: u64,
    reacquisitions: u64,
    symbols: u64,
}

impl DvbtReceiver {
    /// A receiver for complex samples at the channel's native rate of `bandwidth_mhz`.
    pub fn new(bandwidth_mhz: f64) -> Self {
        Self::with_rate(native_rate_hz(bandwidth_mhz))
    }

    /// A receiver for samples at `fs` Hz (must be the OFDM rate of the channel).
    pub fn with_rate(fs: f64) -> Self {
        Self {
            fs,
            clk: ClockResampler::new(),
            clk_out: Vec::new(),
            buf: Vec::new(),
            base: 0,
            state: 0,
            detect: 0,
            mode: 0,
            gi: 0,
            n: 0,
            g: 0,
            k: 0,
            kc: 0,
            sym_start: 0.0,
            timing_acc: 0.0,
            timing_drift: 0.0,
            prev_win: None,
            win_shift: 0,
            acc_phi: 0.0,
            acc_slope: 0.0,
            eps_frac: 0.0,
            rho_avg: 0.0,
            low_run: 0,
            int_shift: 0,
            int_range: 20,
            int_locked: false,
            int_score: Vec::new(),
            int_score_m: Vec::new(),
            mirror: false,
            int_symbols: 0,
            abs_sym: 0,
            back: 0,
            fft: None,
            fbuf: Vec::new(),
            prev_raw: Vec::new(),
            acq: Acq {
                count: 0,
                mode: -1,
                gi: -1,
            },
            search_samples: 0,
            tps_seen: Vec::new(),
            tps_base: 0,
            prev_tps: Vec::new(),
            prev_cp: Vec::new(),
            prev_valid: false,
            tps_ok: false,
            prm: Params::default(),
            cell_id_high: None,
            frame_start_abs: 0,
            tps_failures: 0,
            sec_since_tps: 0.0,
            grid: Vec::new(),
            grid_age: Vec::new(),
            grid_cnt: Vec::new(),
            cp_ref: Vec::new(),
            cp_ref_valid: false,
            interp: GridInterpolator::default(),
            delay: None,
            h: Vec::new(),
            hw: Vec::new(),
            y: Vec::new(),
            yc: Vec::new(),
            grid_filled: 0,
            sigma2: 0.05,
            snr_db: 0.0,
            ce_h1: Vec::new(),
            ce_h2: Vec::new(),
            cp_hist: 0,
            ce_stats: 0,
            ce_d1: 0.0,
            ce_d2: 0.0,
            ce_alpha: 1.0,
            ce_delay_known: false,
            ce_delay_centre: 0.0,
            ce_delay_half: 0.0,
            data_idx: Default::default(),
            role_mode: None,
            streaming: false,
            eq: Vec::new(),
            n0: Vec::new(),
            fec: FecDecoder::new(),
            fec_jobs: None,
            lp: false,
            out: Vec::new(),
            packets_out: 0,
            reacquisitions: 0,
            symbols: 0,
        }
    }

    /// Input sample rate.
    pub fn sample_rate(&self) -> f64 {
        self.fs
    }

    /// Hierarchical multiplexes: deliver the low-priority stream.
    pub fn set_low_priority(&mut self, lp: bool) {
        self.lp = lp;
        self.fec.set_low_priority(lp);
    }

    /// Forgets everything (new channel).
    pub fn reset(&mut self) {
        let (fs, lp) = (self.fs, self.lp);
        *self = Self::with_rate(fs);
        self.set_low_priority(lp);
    }

    /// Takes the decoded 188-byte packets (transport_error_indicator set on unrepaired ones).
    pub fn take_packets(&mut self, out: &mut Vec<u8>) {
        out.append(&mut self.out);
    }

    /// Current status.
    pub fn status(&self) -> RxStatus {
        let locked = self.state != 0;
        RxStatus {
            detect: self.detect,
            state: if self.state == 0 {
                0
            } else if self.tps_ok {
                2
            } else {
                1
            },
            mode: locked.then_some(self.mode),
            guard: locked.then_some(self.gi),
            params: self.tps_ok.then_some(self.prm),
            cfo_hz: if self.n > 0 {
                (self.eps_frac + self.int_shift as f64) * self.fs / self.n as f64
                    * if self.mirror { -1.0 } else { 1.0 }
            } else {
                0.0
            },
            snr_db: self.snr_db,
            mirrored: self.mirror,
            symbols: self.symbols,
            sec_since_tps: self.sec_since_tps,
            fec: *self.fec.stats(),
            packets_out: self.packets_out,
            reacquisitions: self.reacquisitions,
            clock_ppm: self.clk.ppm(),
            net_bitrate: if self.tps_ok {
                net_bitrate(&self.prm, self.fs)
            } else {
                0.0
            },
        }
    }

    fn end(&self) -> i64 {
        self.base + self.buf.len() as i64
    }

    #[inline]
    fn at(&self, i: i64) -> C32 {
        let k = i - self.base;
        if k >= 0 && (k as usize) < self.buf.len() {
            self.buf[k as usize]
        } else {
            ZERO
        }
    }

    fn lose_lock(&mut self) {
        if self.state != 0 {
            self.reacquisitions += 1;
        }
        self.tps_ok = false;
        self.state = 0;
        self.detect = 1;
        self.acq.count = 0;
        self.streaming = false;
        self.fec_job(FecJob::Lost);
    }

    /// Feeds complex samples at the native rate.
    pub fn feed(&mut self, x: &[C32]) {
        // the decoder takes about as long as the demodulator: with enough to do for both, it
        // runs beside it. Both are done when this returns, so the result is the same.
        if x.len() < FEC_THREAD_MIN || self.state == 0 {
            self.demodulate(x);
            return;
        }
        let (jobs, work) = channel();
        let mut fec = std::mem::take(&mut self.fec);
        let mut done = FecDone::default();
        std::thread::scope(|sc| {
            sc.spawn(|| {
                for job in work {
                    done.run(&mut fec, job);
                }
            });
            self.fec_jobs = Some(jobs);
            self.demodulate(x);
            self.fec_jobs = None; // the thread ends when it has done what it was sent
        });
        self.fec = fec;
        self.take_done(done);
    }

    fn fec_job(&mut self, job: FecJob) {
        if let Some(jobs) = &self.fec_jobs {
            // fails only if the thread panicked, which the scope passes on
            let _ = jobs.send(job);
        } else {
            let mut done = FecDone::default();
            done.run(&mut self.fec, job);
            self.take_done(done);
        }
    }

    fn take_done(&mut self, mut done: FecDone) {
        self.packets_out += (done.ts.len() / 188) as u64;
        self.out.append(&mut done.ts);
        if done.packets {
            self.detect = 3;
        }
    }

    fn demodulate(&mut self, x: &[C32]) {
        if x.is_empty() {
            return;
        }
        let mut xs = std::mem::take(&mut self.clk_out);
        xs.clear();
        if self.clk.on {
            self.clk.process(x, &mut xs);
        } else {
            xs.extend_from_slice(x);
        }
        if self.mirror {
            self.buf.extend(xs.iter().map(|v| v.conj()));
        } else {
            self.buf.extend_from_slice(&xs);
        }
        let added = xs.len();
        self.clk_out = xs;
        // samples that are not finite would poison every loop
        let from = self.buf.len() - added;
        for v in self.buf[from..].iter_mut() {
            if !v.re.is_finite() || !v.im.is_finite() {
                *v = ZERO;
            }
        }
        for _ in 0..100_000 {
            if self.state == 0 {
                let need = 6 * (8192 + 2048) + 8192 + 2048;
                if self.buf.len() < need {
                    break;
                }
                if !self.acquire() {
                    let slow = self.search_samples > (2.0 * self.fs) as u64;
                    let drop = self.buf.len() - if slow { need / 8 } else { need / 2 };
                    self.search_samples += drop as u64;
                    self.buf.drain(..drop);
                    self.base += drop as i64;
                    break;
                }
            } else {
                self.search_samples = 0;
                if !self.step() {
                    break;
                }
                let keep = self.sym_start.round() as i64 - 2 * (self.n + self.g) as i64 - 64;
                if keep - self.base > (1 << 20) {
                    let drop = (keep - self.base) as usize;
                    self.buf.drain(..drop);
                    self.base += drop as i64;
                }
            }
        }
    }

    // ---------------------------------------------------------------- acquisition (FFT size, GI)
    fn acquire(&mut self) -> bool {
        struct Cand {
            score: f64,
            mode: i32,
            gi: i32,
            pos: i64,
            corr: C64,
        }
        let mut best = Cand {
            score: 0.0,
            mode: -1,
            gi: -1,
            pos: 0,
            corr: C64::new(0.0, 0.0),
        };
        let b0 = self.base;
        for m in [MODE_2K, MODE_8K, MODE_4K] {
            let n = fft_n(m);
            let avail = self.buf.len();
            if avail < 6 * (n + n / 4) + n + n / 4 {
                continue;
            }
            let bb = avail.min(8 * (n + n / 4) + n);
            let dn = bb - n;
            let pa = &self.buf[avail - bb..];
            let mut cum = Vec::with_capacity(dn + 1);
            let mut en = Vec::with_capacity(dn + 1);
            cum.push(C64::new(0.0, 0.0));
            en.push(0.0f64);
            let (mut acc, mut ea) = (C64::new(0.0, 0.0), 0.0f64);
            for i in 0..dn {
                let a = C64::new(pa[i].re as f64, pa[i].im as f64);
                let b = C64::new(pa[i + n].re as f64, pa[i + n].im as f64);
                acc += a * b.conj();
                ea += 0.5 * (a.norm_sqr() + b.norm_sqr());
                cum.push(acc);
                en.push(ea);
            }
            for g in 0..4u8 {
                let gs = guard_samples(m, g);
                let p = n + gs;
                if dn < gs + p * 3 {
                    continue;
                }
                let d = dn - gs;
                let mut f = vec![0.0f64; p];
                let mut cnt = vec![0u32; p];
                let mut at = 0; // di % p
                for di in 0..d {
                    let c = cum[di + gs] - cum[di];
                    let e = en[di + gs] - en[di];
                    // not norm(): it is several times slower, and this runs for every sample
                    let r = if e > 1e-12 {
                        c.norm_sqr().sqrt() / e
                    } else {
                        0.0
                    };
                    f[at] += r;
                    cnt[at] += 1;
                    at += 1;
                    if at == p {
                        at = 0;
                    }
                }
                let (mut mx, mut mean, mut arg) = (0.0f64, 0.0f64, 0usize);
                for i in 0..p {
                    if cnt[i] > 0 {
                        f[i] /= cnt[i] as f64;
                    }
                    mean += f[i];
                    if f[i] > mx {
                        mx = f[i];
                        arg = i;
                    }
                }
                mean /= p as f64;
                let mut med = f.clone();
                let mid = p / 2;
                med.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
                let floor_f = med[mid];
                let ratio = if floor_f > 0.0 {
                    mx / floor_f
                } else if mean > 0.0 {
                    mx / mean
                } else {
                    0.0
                };
                let score = mx * ratio.min(12.0) / 12.0;
                if mx > 0.12 && ratio > 3.0 && score > best.score {
                    let first = b0 + (avail - bb) as i64;
                    let mut fc = C64::new(0.0, 0.0);
                    let mut di = arg;
                    while di < d {
                        fc += cum[di + gs] - cum[di];
                        di += p;
                    }
                    best = Cand {
                        score,
                        mode: m as i32,
                        gi: g as i32,
                        pos: first + arg as i64,
                        corr: fc / cnt[arg].max(1) as f64,
                    };
                }
            }
        }
        if best.mode < 0 {
            self.acq.count = 0;
            return false;
        }
        self.detect = self.detect.max(1);
        if best.mode == self.acq.mode && best.gi == self.acq.gi {
            self.acq.count += 1;
        } else {
            self.acq = Acq {
                count: 1,
                mode: best.mode,
                gi: best.gi,
            };
        }
        if self.acq.count < 2 {
            return false;
        }
        self.mode = best.mode as u8;
        self.gi = best.gi as u8;
        self.n = fft_n(self.mode);
        self.g = guard_samples(self.mode, self.gi);
        self.k = carriers_k(self.mode);
        self.kc = (self.k - 1) / 2;
        let p = (self.n + self.g) as i64;
        let mut s = best.pos;
        while s < self.end() - 6 * p {
            s += p;
        }
        while s - p >= self.base + 16 {
            s -= p;
        }
        self.sym_start = s as f64;
        self.timing_acc = 0.0;
        self.timing_drift = 0.0;
        self.acc_phi = 0.0;
        self.acc_slope = 0.0;
        self.rho_avg = 0.0;
        self.low_run = 0;
        self.eps_frac = -best.corr.arg() / TWO_PI; // c = sum y[n] conj(y[n+N]) has phase -2 pi eps
        self.back = (self.g / 4).min(24);
        self.fft = Some(FftPlanner::new().plan_fft_forward(self.n));
        self.fbuf = vec![ZERO; self.n];
        self.prev_raw = vec![ZERO; self.n];
        self.delay = Some(DelayTool::new(self.n));
        // a radio 50 ppm off: search +-55 kHz, but not past the guard band: further off, the
        // front end has cut the signal, and in a narrow channel +-55 kHz would be more carriers
        // than the FFT has (every shift would then be tried twice and none would win)
        let guard_band = ((self.n - self.k) / 2) as i32;
        self.int_range = 20
            .max((55e3 / (self.fs / self.n as f64)).ceil() as i32)
            .min(guard_band);
        let ns = (2 * self.int_range + 1) as usize;
        self.int_score = vec![0.0; ns];
        self.int_score_m = vec![0.0; ns];
        self.int_symbols = 0;
        self.int_locked = false;
        self.int_shift = 0;
        self.tps_seen.clear();
        self.tps_base = 0;
        self.prev_valid = false;
        self.prev_win = None;
        self.tps_ok = false;
        self.abs_sym = 0;
        let gn = self.k.div_ceil(3) + 1;
        self.grid = vec![ZERO; gn];
        self.grid_age = vec![255; gn];
        self.grid_cnt = vec![0; gn];
        self.cp_ref = vec![C32::new(1.0, 0.0); continual_pilots(self.mode).len()];
        self.cp_ref_valid = false;
        self.grid_filled = 0;
        self.cp_hist = 0;
        self.ce_stats = 0;
        self.ce_alpha = 1.0;
        self.ce_delay_known = false;
        self.fec_job(FecJob::Reset);
        self.streaming = false;
        self.state = 1;
        true
    }

    // ---------------------------------------------------------------- one symbol
    fn transform(&mut self, s: i64) {
        let n = self.n;
        let w = s + self.g as i64 - self.back as i64;
        let ph0 = -TWO_PI * self.eps_frac * (w % 1_048_576) as f64 / n as f64;
        let dph = -TWO_PI * self.eps_frac / n as f64;
        let k0 = (w - self.base) as usize;
        for ((f, x), t) in self
            .fbuf
            .iter_mut()
            .zip(&self.buf[k0..k0 + n])
            .zip(turns(ph0, dph))
        {
            *f = x * t;
        }
        if let Some(f) = &self.fft {
            f.process(&mut self.fbuf);
        }
        self.y.resize(self.k, ZERO);
        let b0 = (self.int_shift - self.kc as i32).rem_euclid(n as i32) as usize;
        for kk in 0..self.k {
            self.y[kk] = self.fbuf[(b0 + kk) % n];
        }
    }

    fn corr_sum(&self, a: i64, b: i64, len: usize) -> C64 {
        let (oa, ob) = ((a - self.base) as usize, (b - self.base) as usize);
        let (pa, pb) = (&self.buf[oa..oa + len], &self.buf[ob..ob + len]);
        let mut acc = C64::new(0.0, 0.0);
        for (x, y) in pa.iter().zip(pb.iter()) {
            let z = x * y.conj();
            acc += C64::new(z.re as f64, z.im as f64);
        }
        acc
    }

    /// CP correlation around the expected position: (timing error, raw eps, rho).
    fn cp_track(&self, s: i64) -> (f64, f64, f64) {
        let (n, g) = (self.n as i64, self.g);
        let mut best_m = -1.0f64;
        let mut best_d = 0i64;
        let mut best_c = C64::new(0.0, 0.0);
        let mut ms = [0.0f64; 13];
        let x0 = s - 6;
        let mut c = self.corr_sum(x0, x0 + n, g);
        let cd = |v: C32| C64::new(v.re as f64, v.im as f64);
        for d in -6i64..=6 {
            if d > -6 {
                let o = self.at(x0 + d + 5);
                let on = self.at(x0 + d + 5 + n);
                let n1 = self.at(x0 + d + 5 + g as i64);
                let n1n = self.at(x0 + d + 5 + g as i64 + n);
                c += cd(n1) * cd(n1n).conj() - cd(o) * cd(on).conj();
            }
            let m = c.norm();
            ms[(d + 6) as usize] = m;
            if m > best_m {
                best_m = m;
                best_d = d;
                best_c = c;
            }
        }
        let mut frac = 0.0;
        if best_d > -6 && best_d < 6 {
            let i = (best_d + 6) as usize;
            let (a, b, cc) = (ms[i - 1], ms[i], ms[i + 1]);
            let den = a - 2.0 * b + cc;
            if den < 0.0 {
                frac = 0.5 * (a - cc) / den;
            }
        }
        let err = best_d as f64 + frac;
        let eps_raw = -best_c.arg() / TWO_PI;
        let mut e = 0.0f64;
        let st = s + best_d;
        for i in 0..g as i64 {
            e += 0.5 * (self.at(st + i).norm_sqr() as f64 + self.at(st + i + n).norm_sqr() as f64);
        }
        let rho = if e > 1e-12 { best_m / e } else { 0.0 };
        (err, eps_raw, rho)
    }

    fn integer_search(&mut self) {
        let n = self.n as i32;
        let kc = self.kc as i32;
        if self.int_symbols > 0 {
            let cp = continual_pilots(self.mode);
            // the change of every bin since the last symbol, once for all shifts. In a channel 2
            // or 4 times as wide as a signal, the signal passes for one in a longer mode, and
            // this search goes on for as long as it is there
            let changes: Vec<(C64, f64)> = self
                .fbuf
                .iter()
                .zip(&self.prev_raw)
                .map(|(a, b)| {
                    let z = a * b.conj();
                    let z = C64::new(z.re as f64, z.im as f64);
                    (z, z.norm_sqr().sqrt())
                })
                .collect();
            for sh in -self.int_range..=self.int_range {
                let score = |mirror: bool| {
                    let mut acc = C64::new(0.0, 0.0);
                    let mut mag = 0.0;
                    for &k in cp {
                        let k = k as i32;
                        let idx = if mirror {
                            (sh - (k - kc)).rem_euclid(n)
                        } else {
                            (k + sh - kc).rem_euclid(n)
                        } as usize;
                        let (z, size) = changes[idx];
                        acc += z;
                        mag += size;
                    }
                    if mag > 0.0 {
                        acc.norm() / mag
                    } else {
                        0.0
                    }
                };
                let i = (sh + self.int_range) as usize;
                self.int_score[i] += score(false);
                self.int_score_m[i] += score(true);
            }
        }
        self.prev_raw.copy_from_slice(&self.fbuf);
        self.int_symbols += 1;
        if self.int_symbols >= 12 {
            let (mut best, mut bm) = (0usize, -1.0f64);
            for (i, &v) in self.int_score.iter().enumerate() {
                if v > bm {
                    bm = v;
                    best = i;
                }
            }
            let second = self
                .int_score
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != best)
                .map(|(_, &v)| v)
                .fold(-1.0f64, f64::max);
            let bm_m = self.int_score_m.iter().copied().fold(0.0f64, f64::max);
            if bm_m > 1.5 * bm {
                // the pilots line up only with the spectrum turned round: conjugate from here on
                self.mirror = !self.mirror;
                for v in self.buf.iter_mut() {
                    *v = v.conj();
                }
                self.tps_ok = false;
                self.state = 0;
                self.detect = 1;
                self.acq.count = 0;
                return;
            }
            if bm > 0.0 && bm > 1.5 * second {
                self.int_shift = best as i32 - self.int_range;
                self.int_locked = true;
            } else {
                self.int_score.iter_mut().for_each(|v| *v = 0.0);
                self.int_score_m.iter_mut().for_each(|v| *v = 0.0);
                self.int_symbols = 0;
            }
        }
    }

    fn step(&mut self) -> bool {
        let p = (self.n + self.g) as i64;
        let s = self.sym_start.round() as i64;
        if s + p + self.n as i64 + 32 > self.end() {
            return false;
        }
        if s - 16 < self.base {
            self.sym_start += p as f64;
            return true;
        }
        let (terr, eraw, rho) = self.cp_track(s);
        let collapsed = self.rho_avg > 0.0 && self.abs_sym > 40 && rho < 0.3 * self.rho_avg;
        if !collapsed {
            self.rho_avg = if self.rho_avg == 0.0 {
                rho
            } else {
                self.rho_avg + if self.abs_sym < 200 { 0.05 } else { 0.005 } * (rho - self.rho_avg)
            };
        }
        self.low_run = if collapsed { self.low_run + 1 } else { 0 };
        if self.low_run >= 12 {
            // the symbol timing is gone (lost samples, or no signal): search again
            self.lose_lock();
            return true;
        }
        if !self.tps_ok && self.abs_sym > NO_TPS_SYMBOLS {
            // not a signal, or locked beside it: a false lock would never end by itself, as
            // noise keeps the correlation where it started
            self.lose_lock();
            return true;
        }
        // timing loop: fast for the first symbols, then slow; holds still on collapsed symbols
        let pull_in = self.abs_sym < 500;
        if !collapsed {
            self.timing_drift += if pull_in { 0.0016 } else { 0.000025 } * terr;
            self.timing_acc += if pull_in { 0.08 } else { 0.01 } * terr + self.timing_drift;
        } else {
            self.timing_acc += self.timing_drift;
        }
        if self.timing_acc.abs() >= 1.0 {
            let stp = self.timing_acc.round();
            self.sym_start += stp;
            self.timing_acc -= stp;
        }
        // hand the learnt drift to the clock correction once it says more than a couple of ppm
        if !collapsed
            && self.abs_sym >= 60
            && self.abs_sym.is_multiple_of(16)
            && self.timing_drift.abs() > 2e-6 * p as f64
        {
            let rel = self.timing_drift / p as f64;
            let tail = self.buf.len().saturating_sub(CR_T);
            let recent: Vec<C32> = if self.mirror {
                self.buf[tail..].iter().map(|v| v.conj()).collect()
            } else {
                self.buf[tail..].to_vec()
            };
            self.clk.adjust(rel, &recent);
            self.timing_drift = 0.0;
        }
        // fractional CFO loop
        let mut d = eraw - self.eps_frac;
        while d > 0.5 {
            d -= 1.0;
        }
        while d < -0.5 {
            d += 1.0;
        }
        if !collapsed {
            self.eps_frac += 0.15 * d;
        }
        if self.eps_frac > 0.5 || self.eps_frac < -0.5 {
            let st = if self.eps_frac > 0.0 { 1.0 } else { -1.0 };
            self.eps_frac -= st;
            if self.int_locked {
                self.int_shift += st as i32;
            }
        }
        self.win_shift = match self.prev_win {
            None => 0,
            Some(pw) => s - pw - p,
        };
        if self.win_shift.abs() > 16 {
            self.win_shift = 0;
            self.prev_valid = false;
        }
        self.prev_win = Some(s);
        self.transform(s);
        if !self.int_locked {
            self.integer_search();
            if self.state == 0 {
                return true;
            }
            self.sym_start += p as f64;
            self.abs_sym += 1;
            if self.int_locked {
                self.prev_valid = false;
                self.tps_seen.clear();
                self.tps_base = self.abs_sym;
            }
            return true;
        }
        self.process_carriers();
        self.sym_start += p as f64;
        self.abs_sym += 1;
        self.symbols += 1;
        true
    }

    fn prev_turned(&self, v: C32, k: usize) -> C32 {
        if self.win_shift == 0 {
            return v;
        }
        let a =
            TWO_PI * (k as f64 + self.int_shift as f64 - self.kc as f64) * self.win_shift as f64
                / self.n as f64;
        v * C32::new(a.cos() as f32, a.sin() as f32)
    }

    fn process_carriers(&mut self) {
        let tps_k = tps_carriers(self.mode);
        let cp_k = continual_pilots(self.mode);
        // ---- TPS bit: differential BPSK against the previous symbol, with the common turn of
        // the continual pilots taken out
        if self.prev_valid && self.prev_tps.len() == tps_k.len() && self.prev_cp.len() == cp_k.len()
        {
            let mut turn = C64::new(0.0, 0.0);
            for (i, &k) in cp_k.iter().enumerate() {
                let z = self.y[k] * self.prev_turned(self.prev_cp[i], k).conj();
                turn += C64::new(z.re as f64, z.im as f64);
            }
            let tm = turn.norm();
            let unturn = if tm > 1e-12 {
                C32::new((turn.re / tm) as f32, (-turn.im / tm) as f32)
            } else {
                C32::new(1.0, 0.0)
            };
            let mut acc = 0.0f64;
            for (i, &k) in tps_k.iter().enumerate() {
                acc +=
                    (self.y[k] * self.prev_turned(self.prev_tps[i], k).conj() * unturn).re as f64;
            }
            self.tps_seen.push(i8::from(acc < 0.0));
        } else {
            self.tps_seen.push(-1);
        }
        self.prev_tps = tps_k.iter().map(|&k| self.y[k]).collect();
        self.prev_cp = cp_k.iter().map(|&k| self.y[k]).collect();
        self.prev_valid = true;
        if self.tps_seen.len() > 4000 {
            self.tps_seen.drain(..2000);
            self.tps_base += 2000;
        }
        if !self.tps_ok {
            self.find_tps();
        } else {
            self.sec_since_tps += (self.n + self.g) as f64 / self.fs;
        }
        if !self.tps_ok {
            return;
        }
        let sym_idx = ((self.abs_sym - self.frame_start_abs) % 68) as usize;
        if self.low_run > 0 {
            if self.streaming {
                self.push_erasure(sym_idx);
            }
        } else {
            self.estimate_and_decode(sym_idx);
        }
        if sym_idx == 67 {
            self.verify_frame();
        }
    }

    fn find_tps(&mut self) {
        let n = self.tps_seen.len();
        if n < 70 {
            return;
        }
        let start = n.saturating_sub(140);
        for p in start..=n - 70 {
            if self.tps_seen[p + 1] < 0 {
                continue;
            }
            let mut b = [0u8; 68];
            let mut ok = true;
            for i in 0..68 {
                let v = self.tps_seen[p + i];
                if v < 0 && i > 0 {
                    ok = false;
                    break;
                }
                b[i] = v.max(0) as u8;
            }
            if !ok {
                continue;
            }
            if let Some(d) = tps_decode(&b, 0) {
                if d.params.mode != self.mode || d.params.guard != self.gi {
                    continue;
                }
                self.prm = d.params;
                self.cell_id_high = None;
                self.take_cell_id(&d);
                self.frame_start_abs = self.tps_base + p as u64;
                self.tps_ok = true;
                self.sec_since_tps = 0.0;
                self.tps_failures = 0;
                self.detect = self.detect.max(2);
                self.fec_job(FecJob::Configure(self.prm));
                return;
            }
        }
    }

    /// Puts the cell id together from an even frame and the odd frame right after it.
    fn take_cell_id(&mut self, d: &TpsDecoded) {
        self.prm.cell_id_length = d.params.cell_id_length;
        match d.cell_id_byte {
            None => {
                self.cell_id_high = None;
                self.prm.cell_id = 0;
            }
            Some(high) if !d.odd => self.cell_id_high = Some(high),
            Some(low) => {
                if let Some(high) = self.cell_id_high.take() {
                    self.prm.cell_id = u16::from_be_bytes([high, low]);
                }
            }
        }
    }

    fn verify_frame(&mut self) {
        let f0 = self.abs_sym - 67;
        if f0 < self.tps_base || (f0 - self.tps_base) as usize + 68 > self.tps_seen.len() {
            return;
        }
        let o = (f0 - self.tps_base) as usize;
        let mut b = [0u8; 68];
        for i in 0..68 {
            b[i] = self.tps_seen[o + i].max(0) as u8;
        }
        match tps_decode(&b, 2) {
            Some(d) if d.params.mode == self.mode && d.params.guard == self.gi => {
                self.tps_failures = 0;
                self.sec_since_tps = 0.0;
                if !d.params.same_coding(&self.prm) {
                    self.prm = d.params;
                    self.fec_job(FecJob::Configure(self.prm));
                }
                self.take_cell_id(&d);
            }
            _ => {
                self.cell_id_high = None;
                self.tps_failures += 1;
                if self.tps_failures >= 3 {
                    self.lose_lock();
                }
            }
        }
    }

    fn push_erasure(&mut self, sym_idx: usize) {
        let nd = data_carriers(self.mode);
        self.eq.clear();
        self.eq.resize(nd, ZERO);
        self.n0.clear();
        self.n0.resize(nd, 1e6);
        self.fec_push(sym_idx);
    }

    fn fec_push(&mut self, sym_idx: usize) {
        let cells = std::mem::take(&mut self.eq);
        let n0 = std::mem::take(&mut self.n0);
        self.fec_job(FecJob::Symbol { cells, n0, sym_idx });
    }

    fn estimate_and_decode(&mut self, sym_idx: usize) {
        let cp = continual_pilots(self.mode);
        let (k_count, kc, n) = (self.k, self.kc as f64, self.n as f64);
        let c: Vec<C32> = cp.iter().map(|&k| self.y[k] / pilot_value(k)).collect();
        if self.cp_ref_valid {
            // common phase and phase ramp against the continual-pilot reference; a known window
            // step is added first so the fit only measures what is left
            if self.win_shift != 0 {
                self.acc_slope += TWO_PI * self.win_shift as f64 / n;
                self.acc_phi += TWO_PI * self.int_shift as f64 * self.win_shift as f64 / n;
            }
            let mut z = Vec::with_capacity(cp.len());
            let mut tot = C64::new(0.0, 0.0);
            for (i, &k) in cp.iter().enumerate() {
                let a = self.acc_phi + self.acc_slope * (k as f64 - kc);
                let ci = C64::new(c[i].re as f64, c[i].im as f64);
                let r = C64::new(self.cp_ref[i].re as f64, self.cp_ref[i].im as f64);
                let zi = ci * C64::from_polar(1.0, -a) * r.conj();
                tot += zi;
                z.push(zi);
            }
            let phi0 = tot.arg();
            let rot0 = C64::from_polar(1.0, -phi0);
            let (mut sw, mut sx, mut sy, mut sxx, mut sxy) = (0.0, 0.0, 0.0, 0.0, 0.0);
            for (i, &k) in cp.iter().enumerate() {
                let zr = z[i] * rot0;
                let (w, x, yv) = (zr.norm_sqr(), k as f64 - kc, zr.arg());
                sw += w;
                sx += w * x;
                sy += w * yv;
                sxx += w * x * x;
                sxy += w * x * yv;
            }
            let (mut d_slope, mut d_phi) = (0.0, phi0);
            let det = sw * sxx - sx * sx;
            if det > 1e-12 {
                d_slope = (sw * sxy - sx * sy) / det;
                d_phi = phi0 + (sy - d_slope * sx) / sw;
            }
            self.acc_phi += d_phi;
            self.acc_slope += d_slope;
        }
        let (phi, slope) = (self.acc_phi, self.acc_slope);
        self.yc.resize(k_count, ZERO);
        for ((yc, y), t) in self
            .yc
            .iter_mut()
            .zip(&self.y)
            .zip(turns(slope * kc - phi, -slope))
        {
            *yc = y * t;
        }
        for (i, &k) in cp.iter().enumerate() {
            let v = self.yc[k] / pilot_value(k);
            self.cp_ref[i] = if self.cp_ref_valid {
                self.cp_ref[i] * 0.85 + v * 0.15
            } else {
                v
            };
        }
        self.cp_ref_valid = true;
        // noise from the continual pilots against their smoothed reference
        {
            let e: f64 = cp
                .iter()
                .enumerate()
                .map(|(i, &k)| (self.yc[k] / pilot_value(k) - self.cp_ref[i]).norm_sqr() as f64)
                .sum::<f64>()
                / cp.len() as f64;
            let s2 = (e * (16.0 / 9.0) * 1.2).max(1e-6);
            self.sigma2 = 0.9 * self.sigma2 + 0.1 * s2;
        }
        // how fast does the channel change against the noise? sets the pilot averaging gain
        {
            let cv: Vec<C32> = cp.iter().map(|&k| self.yc[k] / pilot_value(k)).collect();
            if self.cp_hist >= 2 && self.ce_h1.len() == cp.len() && self.ce_h2.len() == cp.len() {
                let mut d1 = 0.0;
                let mut d2 = 0.0;
                for i in 0..cp.len() {
                    d1 += (cv[i] - self.ce_h1[i]).norm_sqr() as f64;
                    d2 += (cv[i] - self.ce_h2[i]).norm_sqr() as f64;
                }
                d1 /= cp.len() as f64;
                d2 /= cp.len() as f64;
                if self.ce_stats == 0 {
                    self.ce_d1 = d1;
                    self.ce_d2 = d2;
                } else {
                    self.ce_d1 += 0.08 * (d1 - self.ce_d1);
                    self.ce_d2 += 0.08 * (d2 - self.ce_d2);
                }
                self.ce_stats += 1;
            }
            self.ce_h2 = std::mem::replace(&mut self.ce_h1, cv);
            self.cp_hist = (self.cp_hist + 1).min(2);
            if self.ce_stats >= 8 {
                let r = ((4.0 * self.ce_d1 - self.ce_d2) / 6.0).max(1e-12);
                let q = ((self.ce_d2 - self.ce_d1) / 3.0).max(0.0);
                let (mut best, mut best_e) = (1.0, f64::MAX);
                for i in 1..=20 {
                    let a = i as f64 / 20.0;
                    let e = 16.0 * q * ((1.0 - a) / a).powi(2) + r * a / (2.0 - a);
                    if e < best_e {
                        best_e = e;
                        best = a;
                    }
                }
                self.ce_alpha = best.max(0.1);
            } else {
                self.ce_alpha = 1.0;
            }
        }
        // the scattered pilots of this symbol refresh a quarter of the grid
        let l4 = sym_idx % 4;
        let mut kk = 3 * l4;
        while kk < k_count {
            let gi = kk / 3;
            let v = self.yc[kk] / pilot_value(kk);
            if self.grid_age[gi] > 8 {
                self.grid[gi] = v;
                self.grid_cnt[gi] = 1;
            } else {
                self.grid_cnt[gi] = (self.grid_cnt[gi] + 1).min(1000);
                let a = self.ce_alpha.max(1.0 / self.grid_cnt[gi] as f64) as f32;
                let old = self.grid[gi];
                self.grid[gi] = old + (v - old) * a;
            }
            self.grid_age[gi] = 0;
            kk += 12;
        }
        for (i, &k) in cp.iter().enumerate() {
            if k % 3 == 0 {
                self.grid[k / 3] = self.cp_ref[i];
                self.grid_age[k / 3] = 0;
            }
        }
        for a in self.grid_age.iter_mut() {
            if *a < 250 {
                *a += 1;
            }
        }
        self.grid_filled += 1;
        if self.grid_filled < 4 {
            if self.streaming {
                self.push_erasure(sym_idx);
            }
            return;
        }
        self.equalise(sym_idx);
    }

    fn equalise(&mut self, sym_idx: usize) {
        let (k_count, n, g) = (self.k, self.n, self.g);
        let slope_delay = self.acc_slope * n as f64 / TWO_PI;
        let slope_d = slope_delay.round() as i32;
        let tau0 = self.back as f64 + g as f64 / 2.0 + slope_delay;
        let gm = k_count.div_ceil(3);
        let grid: Vec<C32> = self.grid[..gm.min(self.grid.len())].to_vec();
        let mut h = std::mem::take(&mut self.h);
        if self.ce_delay_known {
            self.interp.run(
                &grid,
                3,
                k_count,
                n,
                self.back as f64 + slope_delay + self.ce_delay_centre,
                &mut h,
                (self.ce_delay_half / (n as f64 / 6.0)).min(1.0),
            );
        } else {
            self.interp.run(&grid, 3, k_count, n, tau0, &mut h, 1.0);
        }
        if self.grid_filled == 8 || (self.grid_filled > 8 && self.grid_filled.is_multiple_of(16)) {
            // the channel's delay spread, measured on a full-window estimate
            let mut hw = std::mem::take(&mut self.hw);
            if self.ce_delay_known {
                self.interp.run(&grid, 3, k_count, n, tau0, &mut hw, 1.0);
            } else {
                hw.clone_from(&h);
            }
            let (gi, ni) = (g as i32, n as i32);
            let lo = (-(gi / 2).max(64)).max(gi / 2 - ni / 6);
            let hi = (gi * 3 / 2).min(gi / 2 + ni / 6);
            let centre = self.back as i32 + slope_d;
            let span = self
                .delay
                .as_mut()
                .and_then(|d| d.delay_span(&hw, lo, hi, centre));
            match span {
                Some((t_min, t_max)) => {
                    let c = 0.5 * (t_min + t_max) as f64;
                    let half = 0.5 * (t_max - t_min) as f64 * 1.4 + 48.0;
                    self.ce_delay_known = half / (n as f64 / 6.0) < 0.9;
                    self.ce_delay_centre = c;
                    self.ce_delay_half = half;
                }
                None => self.ce_delay_known = false,
            }
            self.hw = hw;
        }
        // SNR of the estimate
        {
            let mut sn = 0.0f64;
            let mut cnt = 0;
            let mut kk = 0;
            while kk < k_count {
                sn += h[kk].norm_sqr() as f64;
                cnt += 1;
                kk += 7;
            }
            sn /= cnt.max(1) as f64;
            self.snr_db = 10.0 * (sn / self.sigma2).max(1e-9).log10();
        }
        if self.role_mode != Some(self.mode) {
            for l in 0..4 {
                let roles = carrier_roles(self.mode, l);
                self.data_idx[l] = roles
                    .iter()
                    .enumerate()
                    .filter(|(_, &r)| r == 0)
                    .map(|(k, _)| k)
                    .collect();
            }
            self.role_mode = Some(self.mode);
        }
        let nd = data_carriers(self.mode);
        let dk = &self.data_idx[sym_idx % 4];
        if dk.len() < nd {
            self.h = h;
            return;
        }
        self.eq.resize(nd, ZERO);
        self.n0.resize(nd, 0.0);
        let s2h = (0.5 * self.sigma2) as f32;
        for i in 0..nd {
            let hv = h[dk[i]];
            let r = 1.0 / hv.norm_sqr().max(1e-9);
            self.eq[i] = self.yc[dk[i]] * hv.conj() * r;
            self.n0[i] = s2h * r;
        }
        self.h = h;
        self.fec_push(sym_idx);
        self.streaming = true;
    }
}
