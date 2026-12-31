// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto; Kristijonas Adomaitis and OnAir contributors
// Based on OnAir by Kristijonas Adomaitis - https://on-air.dev
// Part of datvrepeater. The steps follow the DVB-T2 receive front end of tezuka_fw
// (fpga/dvbt/docs/t2_rx_front_end.md, dvbt2_search.h) and OnAir's t2rx_sync.cpp, done in software.

//! The DVB-T2 receiver: complex samples at the native rate in, transport packets out.
//!
//! * P1 detection from the C-A-B structure of the P1 symbol (delayed correlations at 542 and
//!   482 samples with the one-carrier frequency shift), which gives the frame start.
//! * Guard interval and fractional carrier offset from the cyclic prefix of the P2 symbols;
//!   whole carriers of offset from the P2 pilots (differential correlation, so the channel does
//!   not matter).
//! * The carrier offset followed on every symbol from its cyclic prefix.
//! * Channel estimate per frame from the P2 pilots (every third carrier, averaged over the 8
//!   P2 symbols); per symbol, the common phase and the timing slope are followed from the
//!   scattered and continual pilots, and the FFT window is moved when the timing drifts.
//! * L1 from the P2 symbols of every frame, then the back end ([`crate::back`]).

use std::sync::Arc;

use rustfft::num_complex::{Complex32 as C32, Complex64 as C64};
use rustfft::{Fft, FftPlanner};

use crate::back::{BackEnd, FrameStats};
use crate::frame::*;
use crate::l1::{L1Decoder, L1Error, L1Info};

const ZERO: C32 = C32 { re: 0.0, im: 0.0 };
const TAU: f64 = std::f64::consts::TAU;
/// Threshold of the normalised P1 metric (1.0 for a clean P1).
const P1_THRESHOLD: f64 = 0.3;
/// Least agreement of the P2 pilots after a P1, 1 when they all have the phase expected. A
/// signal just too weak to decode gave 0.3; of 15000 false P1 half gave under 0.04, none over 0.13.
const LEAST_AGREEMENT: f32 = 0.15;
/// Whole carriers of frequency offset searched each way, at least.
const ICFO_RANGE: i32 = 64;
/// The guard band, in carriers each way: farther off, the front end has cut the signal.
const GUARD_BAND: i32 = ((FFT - K_TOTAL) / 2) as i32;
/// Offset looked for in Hz, where that is more carriers than `ICFO_RANGE` (narrow channels: a
/// carrier is 35 Hz at 62.5 kHz, and 1 ppm at 1265 MHz is 36 of them).
const CFO_RANGE_HZ: f64 = 55e3;
/// Frames in a row without P1 or L1 before the receiver searches from scratch.
const MAX_MISSES: u32 = 4;

/// Below this sample rate (the channels under 1 MHz) a frame lasts long enough for the channel to
/// change in it.
const SLOW_RATE: f64 = 1e6;

/// What the receiver has found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct T2Status {
    /// 0 searching, 1 P1 found (signal seen), 2 L1 decoded and decoding.
    pub state: u8,
    pub cfg: Option<Cfg>,
    /// Carrier frequency offset in Hz.
    pub cfo_hz: f64,
    /// Pilot SNR (MER of the channel estimate) in dB.
    pub snr_db: f64,
    pub frames: u64,
    pub frames_bad: u64,
    pub l1_failures: u64,
    pub blocks: u64,
    pub bad_blocks: u64,
    pub ldpc_iterations: u64,
    /// Packets handed out so far (not one still held back for its CRC-8 check).
    pub packets_out: u64,
    pub crc_errors: u64,
    /// Packets lost in FEC blocks that did not decode, estimated with the code rate of the
    /// frame they were in.
    pub lost_packets: u64,
    /// Packets completed in the last frame decoded (0 once the signal is lost): the TS is
    /// flowing. Lock decisions use it, so it counts a packet held back for its CRC-8 check.
    pub packets_last_frame: u64,
    pub reacquisitions: u64,
    /// Net TS bit rate of the locked configuration (bit/s).
    pub net_bitrate: f64,
    /// Last L1 error, if it does not decode.
    pub last_l1_error: Option<String>,
}

/// DVB-T2 receiver for the 2K SISO single-PLP signals of [`crate`].
pub struct Dvbt2Receiver {
    fs: f64,
    buf: Vec<C32>,
    base: i64,
    fft: Arc<dyn Fft<f32>>,
    fbuf: Vec<C32>,
    l1: L1Decoder,
    back: Option<BackEnd>,
    // acquisition / tracking
    /// Next sample from which to look for a P1.
    search_from: i64,
    /// Start of the next frame's P1, predicted (tracking).
    next_p1: Option<i64>,
    gi: Option<u8>,
    /// Carrier offset in cycles per sample.
    cfo: f64,
    cfo_known: bool,
    misses: u32,
    sigma2: f64,
    smoother: Smoother,
    snr_db: f64,
    cfg: Option<Cfg>,
    // output and counters
    out: Vec<u8>,
    st: T2Status,
}

struct P1Hit {
    pos: i64,
    metric: f64,
}

impl Dvbt2Receiver {
    /// A receiver for complex samples at the native OFDM rate `fs` (see [`native_rate_hz`]).
    pub fn with_rate(fs: f64) -> Self {
        Self {
            fs,
            buf: Vec::new(),
            base: 0,
            fft: FftPlanner::new().plan_fft_forward(FFT),
            fbuf: vec![ZERO; FFT],
            l1: L1Decoder::new(),
            back: None,
            search_from: 0,
            next_p1: None,
            gi: None,
            cfo: 0.0,
            cfo_known: false,
            misses: 0,
            sigma2: 0.01,
            smoother: Smoother::default(),
            snr_db: 0.0,
            cfg: None,
            out: Vec::new(),
            st: T2Status::default(),
        }
    }

    /// A receiver for a channel of `bandwidth_mhz` (1.7, 5, 6, 7, 8 or the amateur 1 to 4). For the narrow
    /// channels use [`Self::with_rate`]: "0.333" is 1/3 and "0.667" 2/3 MHz exactly.
    pub fn new(bandwidth_mhz: f64) -> Self {
        Self::with_rate(native_rate_hz(bandwidth_mhz))
    }

    pub fn sample_rate(&self) -> f64 {
        self.fs
    }

    /// Forgets everything (new channel).
    pub fn reset(&mut self) {
        *self = Self::with_rate(self.fs);
    }

    pub fn take_packets(&mut self, out: &mut Vec<u8>) {
        out.append(&mut self.out);
    }

    pub fn status(&self) -> T2Status {
        let mut s = self.st.clone();
        s.cfg = self.cfg.clone();
        s.cfo_hz = self.cfo * self.fs;
        s.snr_db = self.snr_db;
        s.state = if self.cfg.is_some() && self.next_p1.is_some() {
            2
        } else if self.next_p1.is_some() || self.gi.is_some() {
            1
        } else {
            0
        };
        s.net_bitrate = self
            .cfg
            .as_ref()
            .map(|c| net_bitrate(c, self.fs))
            .unwrap_or(0.0);
        s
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

    /// Feeds complex samples at the native rate.
    pub fn feed(&mut self, x: &[C32]) {
        self.buf.extend(x.iter().map(|v| {
            if v.re.is_finite() && v.im.is_finite() {
                *v
            } else {
                ZERO
            }
        }));
        loop {
            let progressed = match self.next_p1 {
                Some(p) => self.track(p),
                None => self.search(),
            };
            if !progressed {
                break;
            }
        }
        // keep what the next step can still need
        let keep_from = match self.next_p1 {
            Some(p) => p - 4096,
            None => self.search_from - 4096,
        };
        let drop = (keep_from - self.base).clamp(0, self.buf.len() as i64) as usize;
        if drop > 1 << 16 {
            self.buf.drain(..drop);
            self.base += drop as i64;
        }
    }

    // ------------------------------------------------------------------------ P1

    /// The normalised P1 metric for every start in [from, to), with the samples it needs.
    fn p1_metrics(&self, from: i64, to: i64) -> Vec<f64> {
        let n = (to - from).max(0) as usize;
        if n == 0 {
            return Vec::new();
        }
        // q(m) = r(m) e^{-j 2 pi m / 1024} conj(r(m + 542)), summed over m = s .. s + 541
        // v(m) = r(m + 482) conj(r(m)) e^{-j 2 pi m / 1024}, summed over m = s + 1084 .. s + 1565
        let len = n + 2048;
        let tw: Vec<C64> = (0..1024)
            .map(|i| C64::from_polar(1.0, -TAU * i as f64 / 1024.0))
            .collect();
        let mut cq = vec![C64::new(0.0, 0.0); len + 1];
        let mut cv = vec![C64::new(0.0, 0.0); len + 1];
        let mut ce = vec![0f64; len + 1];
        for i in 0..len {
            let m = from + i as i64;
            let r = self.at(m);
            let rc = C64::new(r.re as f64, r.im as f64);
            let w = tw[m.rem_euclid(1024) as usize];
            let r542 = self.at(m + 542);
            let r482 = self.at(m + 482);
            let q = rc * w * C64::new(r542.re as f64, -r542.im as f64);
            let v = C64::new(r482.re as f64, r482.im as f64) * rc.conj() * w;
            cq[i + 1] = cq[i] + q;
            cv[i + 1] = cv[i] + v;
            ce[i + 1] = ce[i] + rc.norm_sqr();
        }
        let mut out = Vec::with_capacity(n);
        for s in 0..n {
            let c = cq[s + 542] - cq[s];
            let b = cv[s + 1566] - cv[s + 1084];
            let e = ce[s + 2048] - ce[s];
            out.push(if e > 0.0 {
                // not norm(): it is several times slower, and this runs for every sample
                (c.norm_sqr().sqrt() + b.norm_sqr().sqrt()) / (0.5 * e)
            } else {
                0.0
            });
        }
        out
    }

    /// The best P1 start in [from, to) above the threshold.
    fn find_p1(&self, from: i64, to: i64) -> Option<P1Hit> {
        let m = self.p1_metrics(from, to);
        let (i, &v) = m.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1))?;
        (v >= P1_THRESHOLD).then_some(P1Hit {
            pos: from + i as i64,
            metric: v,
        })
    }

    /// Search state: looks for a P1 in the samples received.
    fn search(&mut self) -> bool {
        const CHUNK: i64 = 16384;
        if self.search_from < self.base {
            self.search_from = self.base;
        }
        // the hit and the 8 P2 symbols of the longest guard interval after it
        let need = CHUNK + 2048 + 2048 + 8 * (2048 + 512) + 256;
        if self.end() - self.search_from < need {
            return false;
        }
        let from = self.search_from;
        match self.find_p1(from, from + CHUNK) {
            None => {
                self.search_from = from + CHUNK;
                true
            }
            Some(hit) => {
                // the true peak may lie just after the chunk
                let refined = self.find_p1(hit.pos, hit.pos + 1024).unwrap_or(hit);
                self.search_from = refined.pos + 2048;
                if self.acquire(refined.pos) {
                    self.next_p1 = Some(refined.pos);
                    let _ = refined.metric;
                }
                true
            }
        }
    }

    /// After a P1 at `p`: guard interval, fractional and whole carrier offset.
    fn acquire(&mut self, p: i64) -> bool {
        let s0 = p + P1_LEN as i64;
        let mut best = (0u8, 0f64, C64::new(0.0, 0.0));
        for gi in 0..4u8 {
            let ng = (FFT >> (5 - gi)) as i64;
            let mut corr = C64::new(0.0, 0.0);
            let mut e = 0f64;
            for l in 0..N_P2 as i64 {
                let s = s0 + l * (FFT as i64 + ng);
                for i in 0..ng {
                    let a = self.at(s + i);
                    let b = self.at(s + i + FFT as i64);
                    corr +=
                        C64::new(a.re as f64, a.im as f64) * C64::new(b.re as f64, -b.im as f64);
                    e += 0.5 * (a.norm_sqr() + b.norm_sqr()) as f64;
                }
            }
            let rho = if e > 0.0 { corr.norm() / e } else { 0.0 };
            if rho > best.1 {
                best = (gi, rho, corr);
            }
        }
        if best.1 < 0.25 {
            return false;
        }
        let gi = best.0;
        let frac = -best.2.arg() / (TAU * FFT as f64);
        // whole carriers from the first P2 symbol
        let ng = FFT >> (5 - gi);
        let win = s0 + (ng - ng / 4) as i64;
        let y = self.symbol_fft(win, frac, 0.0);
        let probe = self.probe_frame();
        let mut best_c = (0i32, 0f64);
        let range =
            ((CFO_RANGE_HZ * FFT as f64 / self.fs).ceil() as i32).clamp(ICFO_RANGE, GUARD_BAND);
        for c in -range..=range {
            let mut acc = C32::new(0.0, 0.0);
            let mut k = 0usize;
            while k + 3 < K_TOTAL {
                let a = y[bin(k, c)] * probe.pilot_sign(0, k);
                let b = y[bin(k + 3, c)] * probe.pilot_sign(0, k + 3);
                acc += b * a.conj();
                k += 3;
            }
            let v = acc.norm() as f64;
            if v > best_c.1 {
                best_c = (c, v);
            }
        }
        // the pilots of a signal agree all over the channel; a strong narrow one inside it lines
        // up only a few of them, however strong these are
        let mut agree = C32::new(0.0, 0.0);
        for k in (0..K_TOTAL - 3).step_by(3) {
            let a = y[bin(k, best_c.0)] * probe.pilot_sign(0, k);
            let b = y[bin(k + 3, best_c.0)] * probe.pilot_sign(0, k + 3);
            let v = b * a.conj();
            agree += v / v.norm().max(f32::MIN_POSITIVE);
        }
        if agree.norm() < LEAST_AGREEMENT * (K_TOTAL / 3) as f32 {
            return false;
        }
        self.gi = Some(gi);
        self.cfo = frac + best_c.0 as f64 / FFT as f64;
        self.cfo_known = true;
        true
    }

    fn probe_frame(&self) -> Frame {
        let c = Cfg {
            pp: 4,
            num_t2_frames: 2,
            data_symbols: 16,
            fec_blocks: 1,
            ..Default::default()
        };
        Frame::new(&c).expect("probe")
    }

    /// Correlation of the cyclic prefix that starts at `s` with the end of its symbol, without
    /// its first quarter, where echoes of the symbol before are strongest.
    fn prefix_correlation(&self, s: i64, ng: usize) -> C64 {
        let mut corr = C64::new(0.0, 0.0);
        for i in (ng / 4) as i64..ng as i64 {
            let a = self.at(s + i);
            let b = self.at(s + i + FFT as i64);
            corr += C64::new(a.re as f64, a.im as f64) * C64::new(b.re as f64, -b.im as f64);
        }
        corr
    }

    /// FFT of 2048 samples from `start`, carrier offset `cfo` (cycles per sample) removed;
    /// `phase` is the phase of that offset at `start`, in cycles. Bin order: index `bin(k, 0)`
    /// holds carrier k.
    fn symbol_fft(&mut self, start: i64, cfo: f64, phase: f64) -> Vec<C32> {
        let mut b = std::mem::take(&mut self.fbuf);
        for (i, v) in b.iter_mut().enumerate() {
            let m = start + i as i64;
            let ph = -TAU * (phase + cfo * i as f64).fract();
            *v = self.at(m) * C32::from_polar(1.0, ph as f32);
        }
        self.fft.process(&mut b);
        let y = b.clone();
        self.fbuf = b;
        y
    }

    // ------------------------------------------------------------------------ tracking

    fn lose(&mut self) {
        if self.cfg.is_some() || self.next_p1.is_some() {
            self.st.reacquisitions += 1;
        }
        self.st.packets_last_frame = 0;
        if let Some(p) = self.next_p1 {
            self.search_from = p + 2048;
        }
        self.next_p1 = None;
        self.gi = None;
        self.cfg = None;
        self.back = None;
        self.cfo_known = false;
        self.misses = 0;
    }

    /// One frame from its P1 at `p` (predicted). Returns false when samples are missing.
    fn track(&mut self, p_pred: i64) -> bool {
        let gi = match self.gi {
            Some(g) => g,
            None => {
                self.lose();
                return true;
            }
        };
        let ng = FFT >> (5 - gi);
        let sym = FFT + ng;
        // a frame's length is known from L1; before, the P2 symbols are enough
        let symbols = self
            .cfg
            .as_ref()
            .map(|c| N_P2 + c.data_symbols)
            .unwrap_or(N_P2);
        let frame_len = (P1_LEN + symbols * sym) as i64;
        let need = p_pred + 160 + frame_len + 2048 + 160 + 2048;
        if self.end() < need {
            return false;
        }
        // refine the P1 position
        let p = match self.find_p1(p_pred - 128, p_pred + 129) {
            Some(h) => h.pos,
            None => {
                self.misses += 1;
                if self.misses > MAX_MISSES {
                    self.lose();
                    return true;
                }
                p_pred
            }
        };
        // The offset is followed on every symbol: in a narrow channel a frame lasts up to 1 s,
        // and a clock that wanders a few Hz in that time is a good part of a carrier. The whole
        // carriers stay as they are.
        let s0 = p + P1_LEN as i64;
        let prefixes: Vec<C64> = (0..symbols.min(N_P2 + CarrierTrack::AHEAD))
            .map(|l| self.prefix_correlation(s0 + (l * sym) as i64, ng))
            .collect();
        let mut carrier = CarrierTrack::new(self.cfo, sym, prefixes);
        let backoff = ng / 4;
        let mut win_adj: i64 = 0;
        let start = |l: usize, adj: i64| p + (P1_LEN + l * sym + ng - backoff) as i64 + adj;

        // ---- P2: raw pilot estimates
        let probe = self.probe_frame();
        let pilots_p2: Vec<usize> = (0..K_TOTAL).filter(|k| k % 3 == 0).collect();
        let mut ys: Vec<Vec<C32>> = Vec::with_capacity(N_P2);
        // in a slow channel: where each symbol's window was, and the phase in its middle
        let slow = self.fs < SLOW_RATE;
        let mut seen: Vec<SymbolPhase> = Vec::new();
        for l in 0..N_P2 {
            let (cfo, phase) = carrier.next((ng - backoff) as i64);
            ys.push(self.symbol_fft(start(l, 0), cfo, phase));
            if slow {
                seen.push(SymbolPhase::new(start(l, 0), cfo, phase));
            }
        }
        let amp = probe.p2_amp;
        let raw = |l: usize, k: usize, ys: &Vec<Vec<C32>>| {
            ys[l][bin(k, 0)] / (amp * probe.pilot_sign(l, k))
        };
        let g0: Vec<C32> = pilots_p2.iter().map(|&k| raw(0, k, &ys)).collect();
        let mut gsum = g0.clone();
        let mut rots = [(0f64, 0f64); N_P2];
        for l in 1..N_P2 {
            let h: Vec<C32> = pilots_p2.iter().map(|&k| raw(l, k, &ys)).collect();
            let r = estimate_rotation(&pilots_p2, &h, &g0, (0.0, 0.0));
            rots[l] = r;
            for (i, &k) in pilots_p2.iter().enumerate() {
                gsum[i] += h[i] * rot(r, k).conj();
            }
        }
        let gp: Vec<C32> = gsum.iter().map(|v| v / N_P2 as f32).collect();
        // noise from the spread of the 8 estimates
        let mut nsum = 0f64;
        let mut psum = 0f64;
        for l in 0..N_P2 {
            for (i, &k) in pilots_p2.iter().enumerate() {
                let h = raw(l, k, &ys) * rot(rots[l], k).conj();
                nsum += (h - gp[i]).norm_sqr() as f64;
            }
        }
        for v in &gp {
            psum += v.norm_sqr() as f64;
        }
        let cnt = (N_P2 * pilots_p2.len()) as f64;
        let var_h = nsum / cnt * N_P2 as f64 / (N_P2 as f64 - 1.0); // noise of one raw estimate
        let sigma_c2 = (var_h * (amp * amp) as f64).max(1e-9); // complex noise of a carrier
        let mean_h2 = psum / pilots_p2.len() as f64;
        self.sigma2 = sigma_c2;
        self.snr_db = 10.0 * (mean_h2 / sigma_c2).max(1e-6).log10();
        // noise of the mean of the P2 symbols, against the channel
        let rel = var_h / N_P2 as f64 / mean_h2.max(1e-12);
        let g = self.smoother.run(&gp, rel);

        // ---- P2 cells and L1
        let mut p2cells = Vec::with_capacity(N_P2 * C_P2);
        let mut p2n0 = Vec::with_capacity(N_P2 * C_P2);
        for l in 0..N_P2 {
            for k in 0..K_TOTAL {
                if probe.map_p2[k] == CAR_DATA {
                    let h = g[k] * rot(rots[l], k);
                    let hh = h.norm_sqr().max(1e-12);
                    p2cells.push(ys[l][bin(k, 0)] / h);
                    p2n0.push((sigma_c2 / (2.0 * hh as f64)) as f32);
                }
            }
        }
        let l1 = self.l1.decode(&p2cells, &p2n0);
        let (cfg, info): (Cfg, Option<L1Info>) = match l1 {
            Ok((c, i)) => {
                self.st.last_l1_error = None;
                (c, Some(i))
            }
            Err(e) => {
                self.st.l1_failures += 1;
                self.st.last_l1_error = Some(match &e {
                    L1Error::Pre => "L1-pre CRC".into(),
                    L1Error::Post => "L1-post CRC".into(),
                    L1Error::Unsupported(s) => s.clone(),
                });
                match (&self.cfg, e) {
                    (Some(c), L1Error::Pre | L1Error::Post) => (c.clone(), None),
                    _ => {
                        self.misses += 1;
                        if self.cfg.is_none() || self.misses > MAX_MISSES {
                            self.lose();
                        } else {
                            self.next_p1 = Some(p + frame_len);
                        }
                        return true;
                    }
                }
            }
        };
        if info.is_some() {
            self.misses = 0;
        } else {
            self.misses += 1;
            if self.misses > MAX_MISSES {
                self.lose();
                return true;
            }
        }
        if cfg.gi != gi {
            // the guard interval found does not agree with L1: start this frame again
            self.gi = Some(cfg.gi);
            self.cfg = None;
            self.back = None;
            return true;
        }
        let new_cfg = self.cfg.as_ref() != Some(&cfg);
        if new_cfg {
            match BackEnd::new(&cfg) {
                Ok(b) => {
                    self.back = Some(b);
                    self.cfg = Some(cfg.clone());
                }
                Err(_) => {
                    self.st.last_l1_error = Some(format!("cannot decode {}", cfg.describe()));
                    self.lose();
                    return true;
                }
            }
            // the frame length changed: make sure its samples are here
            let frame_len = (P1_LEN + (N_P2 + cfg.data_symbols) * sym) as i64;
            if self.end() < p + 160 + frame_len + 2048 + 160 + 2048 {
                self.next_p1 = Some(p);
                return false;
            }
        }
        let back = match self.back.take() {
            Some(b) => b,
            None => {
                self.lose();
                return true;
            }
        };
        let frame = &back.frame;
        let symbols = frame.symbols;
        let frame_len = (P1_LEN + symbols * sym) as i64;

        // ---- data symbols
        let mut cells = Vec::with_capacity(frame.frame_cells);
        let mut n0 = Vec::with_capacity(frame.frame_cells);
        for l in 0..N_P2 {
            for k in 0..K_TOTAL {
                if frame.map_p2[k] == CAR_DATA {
                    let h = g[k] * rot(rots[l], k);
                    cells.push(ys[l][bin(k, 0)] / h);
                    n0.push((sigma_c2 / (2.0 * h.norm_sqr().max(1e-12) as f64)) as f32);
                }
            }
        }
        let mut r_prev = rots[N_P2 - 1];
        let mut phis = Vec::with_capacity(symbols);
        let mut nres = 0f64;
        let mut nres_cnt = 0usize;
        for l in N_P2..symbols {
            while carrier.prefixes.len() < symbols.min(l + 1 + CarrierTrack::AHEAD) {
                let at = s0 + (carrier.prefixes.len() * sym) as i64 + win_adj;
                let c = self.prefix_correlation(at, ng);
                carrier.prefixes.push(c);
            }
            let (cfo, phase) = carrier.next((ng - backoff) as i64 + win_adj);
            let y = self.symbol_fft(start(l, win_adj), cfo, phase);
            let map = frame.map(l);
            let mut pk = Vec::with_capacity(256);
            let mut ph = Vec::with_capacity(256);
            let mut pg = Vec::with_capacity(256);
            for k in 0..K_TOTAL {
                let t = map[k];
                if t == CAR_SCATTERED || t == CAR_CONTINUAL {
                    pk.push(k);
                    ph.push(y[bin(k, 0)] / (frame.pilot_amp(t) * frame.pilot_sign(l, k)));
                    pg.push(g[k]);
                }
            }
            let r = estimate_rotation(&pk, &ph, &pg, r_prev);
            for (i, &k) in pk.iter().enumerate() {
                let t = map[k];
                let a = frame.pilot_amp(t) as f64;
                nres += (ph[i] - pg[i] * rot(r, k)).norm_sqr() as f64 * a * a;
                nres_cnt += 1;
            }
            for k in 0..K_TOTAL {
                if map[k] == CAR_DATA {
                    let h = g[k] * rot(r, k);
                    cells.push(y[bin(k, 0)] / h);
                    n0.push((sigma_c2 / (2.0 * h.norm_sqr().max(1e-12) as f64)) as f32);
                }
            }
            phis.push(r.0);
            if slow {
                let mut s = SymbolPhase::new(start(l, win_adj), cfo, phase);
                s.rot = r;
                seen.push(s);
            }
            r_prev = r;
            // move the window when the timing has drifted by more than two samples
            if r.1.abs() >= 2.0 {
                let m = r.1.round() as i64;
                win_adj -= m;
                r_prev.1 -= m as f64;
            }
        }
        if nres_cnt > 0 {
            // the data pilots also see the error of the estimate: a fair upper bound of the noise
            let s2 = nres / nres_cnt as f64;
            if s2 < 4.0 * sigma_c2 {
                self.snr_db = 10.0 * (mean_h2 / ((s2 + sigma_c2) / 2.0)).max(1e-6).log10();
            }
        }
        // the next frame goes on from the end of this one; what is left of the frequency error
        // is in the common phase over the frame
        self.cfo = carrier.cfo;
        if phis.len() >= 4 {
            let mut acc = C64::new(0.0, 0.0);
            for w in phis.windows(2) {
                acc += C64::from_polar(1.0, w[1] - w[0]);
            }
            let dphi = acc.arg();
            self.cfo += 0.5 * dphi / (TAU * sym as f64);
        }
        if slow {
            for (s, r) in seen.iter_mut().zip(&rots) {
                s.rot = *r;
            }
            self.follow_channel(frame, &mut seen, &g, &mut cells, &mut n0);
        }
        let mut back = back;
        let mut ts = Vec::new();
        let fs = back.decode_frame(&cells, &n0, &mut ts);
        self.out.extend_from_slice(&ts);
        self.back = Some(back);
        self.account(&fs, ts.len() / 188);
        self.next_p1 = Some(p + frame_len + win_adj);
        true
    }

    /// Equalises a frame of a narrow channel again, now that all of it has been seen. It lasts up
    /// to 1 s and a symbol up to 36 ms, so neither the phase within a symbol nor the channel
    /// within the frame stands still: the phase is drawn from the middle of one symbol to the
    /// next, and the channel `g` of the P2 symbols is corrected with the pilots around each
    /// symbol. The noise is measured on each symbol.
    fn follow_channel(
        &mut self,
        frame: &Frame,
        seen: &mut [SymbolPhase],
        g: &[C32],
        cells: &mut Vec<C32>,
        n0: &mut Vec<f32>,
    ) {
        // the phase in the middle of every symbol, without jumps of whole turns
        let mut mid: Vec<(f64, f64)> = Vec::with_capacity(seen.len());
        let mut turn = 0f64;
        for s in seen.iter() {
            let left = s.rot.0 / TAU;
            turn = left - (left - turn).round();
            mid.push(((s.start + FFT as i64 / 2) as f64, s.middle + turn));
        }
        let mut ys = Vec::with_capacity(seen.len());
        for (l, s) in seen.iter_mut().enumerate() {
            ys.push(self.symbol_fft_along(s.start, &mid, l));
            // the phase is taken out: the timing is left
            s.rot.0 = 0.0;
        }

        // ---- what the pilots say, against the channel `g`
        let mut field = ChannelDrift::new(seen.len(), g);
        let mut pilots: Vec<Vec<(usize, f32, C32)>> = Vec::with_capacity(seen.len());
        let mut gains = Vec::with_capacity(seen.len());
        for (l, s) in seen.iter_mut().enumerate() {
            let map = frame.map(l);
            let (mut pk, mut ph, mut pg, mut pa) = (vec![], vec![], vec![], vec![]);
            for k in 0..K_TOTAL {
                let a = if l < N_P2 {
                    if k % 3 != 0 {
                        continue;
                    }
                    frame.p2_amp
                } else if map[k] == CAR_SCATTERED || map[k] == CAR_CONTINUAL {
                    frame.pilot_amp(map[k])
                } else {
                    continue;
                };
                pk.push(k);
                ph.push(ys[l][bin(k, 0)] / (a * frame.pilot_sign(l, k)));
                pg.push(g[k]);
                pa.push(a);
            }
            s.rot = estimate_rotation(&pk, &ph, &pg, s.rot);
            // the level of the whole symbol
            let (mut num, mut den) = (0f64, 1e-12f64);
            for (i, &k) in pk.iter().enumerate() {
                let c = pg[i] * rot(s.rot, k);
                num += f64::from((ph[i] * c.conj()).re);
                den += f64::from(c.norm_sqr());
            }
            let gain = (num / den).max(0.05) as f32;
            gains.push(gain);
            let mut seen_here = Vec::with_capacity(pk.len());
            for (i, &k) in pk.iter().enumerate() {
                let d = ph[i] * rot(s.rot, k).conj() / gain - pg[i];
                field.add(l, k, d, pa[i] * pa[i]);
                seen_here.push((k, pa[i], d));
            }
            pilots.push(seen_here);
        }
        // (the noise the P2 symbols showed is enough to tell a drift from none)
        field.smooth(self.sigma2 as f32);

        // ---- the cells
        cells.clear();
        n0.clear();
        for (l, s) in seen.iter().enumerate() {
            let map = if l < N_P2 {
                &frame.map_p2[..]
            } else {
                frame.map(l)
            };
            let drift = field.at(l);
            let gain = gains[l];
            let mut noise = 0f64;
            for &(k, a, d) in &pilots[l] {
                noise += f64::from((d - drift[k]).norm_sqr() * a * a * gain * gain);
            }
            let noise = (noise / pilots[l].len().max(1) as f64).max(1e-9);
            for k in 0..K_TOTAL {
                if map[k] == CAR_DATA {
                    let h = (g[k] + drift[k]) * rot(s.rot, k) * gain;
                    cells.push(ys[l][bin(k, 0)] / h);
                    n0.push((noise / (2.0 * h.norm_sqr().max(1e-12) as f64)) as f32);
                }
            }
        }
    }

    /// [`Self::symbol_fft`] of symbol `l` with the phase drawn through the points `mid` (sample,
    /// cycles), the middles of the symbols.
    fn symbol_fft_along(&mut self, start: i64, mid: &[(f64, f64)], l: usize) -> Vec<C32> {
        let line = |a: usize, b: usize| (mid[b].1 - mid[a].1) / (mid[b].0 - mid[a].0);
        let (first, last) = (0, mid.len() - 1);
        let before = line(l.max(first + 1) - 1, l.max(first + 1));
        let after = line(l.min(last - 1), l.min(last - 1) + 1);
        let mut b = std::mem::take(&mut self.fbuf);
        for (i, v) in b.iter_mut().enumerate() {
            let m = start + i as i64;
            let t = m as f64 - mid[l].0;
            let ph = mid[l].1 + t * if t < 0.0 { before } else { after };
            *v = self.at(m) * C32::from_polar(1.0, (-TAU * ph.fract()) as f32);
        }
        self.fft.process(&mut b);
        let y = b.clone();
        self.fbuf = b;
        y
    }

    /// `sent`: packets the frame added to the output.
    fn account(&mut self, fs: &FrameStats, sent: usize) {
        self.st.frames += 1;
        if fs.bad_blocks > 0 {
            self.st.frames_bad += 1;
        }
        self.st.blocks += fs.blocks as u64;
        self.st.bad_blocks += fs.bad_blocks as u64;
        self.st.ldpc_iterations += fs.ldpc_iterations as u64;
        self.st.packets_out += sent as u64;
        self.st.packets_last_frame = fs.packets as u64;
        self.st.crc_errors += fs.crc_errors as u64;
        if let Some(back) = self.back.as_ref() {
            self.st.lost_packets += fs.bad_blocks as u64 * back.packets_per_block();
        }
    }
}

impl T2Status {
    /// L1 decoded and the last frame gave packets.
    pub fn ts_flowing(&self) -> bool {
        self.state == 2 && self.packets_last_frame > 0
    }
}

/// The carrier offset through a frame, symbol by symbol, from the cyclic prefixes. The phase runs
/// on without a step from one symbol to the next.
struct CarrierTrack {
    /// Correlation of each symbol's prefix, as far as known.
    prefixes: Vec<C64>,
    /// Samples from one symbol to the next.
    sym: usize,
    /// The next symbol.
    l: usize,
    /// Offset of the last symbol, cycles per sample.
    cfo: f64,
    /// Phase at the start of the last symbol, cycles.
    phase: f64,
}

impl CarrierTrack {
    /// Symbols before and after one that are averaged with it.
    const AHEAD: usize = 2;

    /// `cfo` is the offset before the frame, right to half a carrier.
    fn new(cfo: f64, sym: usize, prefixes: Vec<C64>) -> Self {
        Self {
            prefixes,
            sym,
            l: 0,
            cfo,
            phase: 0.0,
        }
    }

    /// Offset of the next symbol, and its phase (cycles) `at` samples after the symbol's start.
    fn next(&mut self, at: i64) -> (f64, f64) {
        let to = self.prefixes.len().min(self.l + 1 + Self::AHEAD);
        let sum: C64 = self.prefixes[self.l.saturating_sub(Self::AHEAD)..to]
            .iter()
            .sum();
        let mut d = -sum.arg() / (TAU * FFT as f64) - self.cfo;
        d -= (d * FFT as f64).round() / FFT as f64;
        let cfo = self.cfo + d;
        if self.l > 0 {
            self.phase += (self.cfo + cfo) / 2.0 * self.sym as f64;
        }
        self.cfo = cfo;
        self.l += 1;
        (cfo, self.phase + cfo * at as f64)
    }
}

/// How a symbol was received the first time.
struct SymbolPhase {
    /// First sample of its FFT.
    start: i64,
    /// Phase taken out at the middle of the FFT, cycles.
    middle: f64,
    /// Common phase and timing left ([`estimate_rotation`]).
    rot: (f64, f64),
}

impl SymbolPhase {
    fn new(start: i64, cfo: f64, phase: f64) -> Self {
        Self {
            start,
            middle: phase + cfo * (FFT / 2) as f64,
            rot: (0.0, 0.0),
        }
    }
}

/// How the channel moves away from the one of the P2 symbols, from pilots that are only on some
/// carriers of each symbol: on every third carrier a straight line in time through the pilots
/// of the symbols around, together with the carriers next to it.
struct ChannelDrift {
    symbols: usize,
    /// For each symbol and third carrier: sums of w, w d.
    sums: Vec<(f32, C32)>,
    /// The result, on every third carrier.
    drift: Vec<C32>,
    /// Phase of the channel from one carrier to the next, radians. The FFT window starts before
    /// the symbol does (by 128 samples with GI 1/4), so the channel turns quickly over the
    /// carriers; `sums` and `drift` are without that turn, which would cancel them in the mean.
    turn: f64,
}

impl ChannelDrift {
    const GRID: usize = K_TOTAL.div_ceil(3);
    /// Symbols and grid carriers on either side that count.
    const TIME: usize = 6;
    const CARRIERS: usize = 4;

    /// `g`: the channel that the drifts are measured against.
    fn new(symbols: usize, g: &[C32]) -> Self {
        let step: C32 = g.windows(2).map(|w| w[1] * w[0].conj()).sum();
        Self {
            turn: f64::from(step.arg()),
            symbols,
            sums: vec![(0.0, ZERO); symbols * Self::GRID],
            drift: Vec::new(),
        }
    }

    /// Pilot `k` of symbol `l` is `d` off, with weight `w`.
    fn add(&mut self, l: usize, k: usize, d: C32, w: f32) {
        if k.is_multiple_of(3) {
            let s = &mut self.sums[l * Self::GRID + k / 3];
            s.0 += w;
            s.1 += d * C32::from_polar(w, -(self.turn * k as f64) as f32);
        }
    }

    /// `noise`: of a pilot of weight 1. A symbol's drift counts as far as it is more than noise.
    fn smooth(&mut self, noise: f32) {
        let n = Self::GRID;
        // over the carriers
        // (sums of w, w d, and of the squares the noise adds up with)
        let mut wide = vec![(0f32, ZERO, 0f32); self.sums.len()];
        for (row, out) in self.sums.chunks(n).zip(wide.chunks_mut(n)) {
            for (i, o) in out.iter_mut().enumerate() {
                let from = i.saturating_sub(Self::CARRIERS);
                for (j, s) in row
                    .iter()
                    .enumerate()
                    .take(i + Self::CARRIERS + 1)
                    .skip(from)
                {
                    let w = 1.0 - i.abs_diff(j) as f32 / (Self::CARRIERS + 1) as f32;
                    o.0 += s.0 * w;
                    o.1 += s.1 * w;
                    o.2 += s.0 * w * w;
                }
            }
        }
        // a line over the symbols
        self.drift = vec![ZERO; self.sums.len()];
        for l in 0..self.symbols {
            let (mut power, mut expected) = (0f32, 0f32);
            let symbols = l.saturating_sub(Self::TIME)..(l + Self::TIME + 1).min(self.symbols);
            for i in 0..n {
                let (mut w0, mut w1, mut w2) = (0f32, 0f32, 0f32);
                let (mut d0, mut d1) = (ZERO, ZERO);
                for m in symbols.clone() {
                    let t = (m as f32 - l as f32) / (Self::TIME + 1) as f32;
                    let k = 1.0 - t.abs();
                    let (w, d, _) = wide[m * n + i];
                    w0 += k * w;
                    w1 += k * w * t;
                    w2 += k * w * t * t;
                    d0 += d * k;
                    d1 += d * (k * t);
                }
                let det = w0 * w2 - w1 * w1;
                // drift = sum over the symbols of (a + b t) k d
                let (a, b) = if det > 1e-3 * w0 * w0 {
                    (w2 / det, -w1 / det)
                } else if w0 > 0.0 {
                    (1.0 / w0, 0.0)
                } else {
                    continue;
                };
                let drift = d0 * a + d1 * b;
                self.drift[l * n + i] = drift;
                power += drift.norm_sqr();
                for m in symbols.clone() {
                    let t = (m as f32 - l as f32) / (Self::TIME + 1) as f32;
                    let c = (a + b * t) * (1.0 - t.abs());
                    expected += c * c * wide[m * n + i].2 * noise;
                }
            }
            let real = (1.0 - expected / power.max(1e-12)).clamp(0.0, 1.0);
            for d in &mut self.drift[l * n..(l + 1) * n] {
                *d *= real;
            }
        }
    }

    /// The drift at every carrier of symbol `l`.
    fn at(&self, l: usize) -> Vec<C32> {
        let row = &self.drift[l * Self::GRID..(l + 1) * Self::GRID];
        (0..K_TOTAL)
            .map(|k| {
                let (i, f) = (k / 3, (k % 3) as f32 / 3.0);
                let next = row[(i + 1).min(Self::GRID - 1)];
                (row[i] * (1.0 - f) + next * f)
                    * C32::from_polar(1.0, (self.turn * k as f64) as f32)
            })
            .collect()
    }
}

/// The FFT bin of carrier k with `c` whole carriers of offset.
#[inline]
fn bin(k: usize, c: i32) -> usize {
    (k as i64 - 852 + c as i64).rem_euclid(FFT as i64) as usize
}

/// The rotation e^{j(phi + 2 pi (k - 852) tau / N)} of carrier k.
#[inline]
fn rot(r: (f64, f64), k: usize) -> C32 {
    C32::from_polar(
        1.0,
        (r.0 + TAU * (k as f64 - 852.0) * r.1 / FFT as f64) as f32,
    )
}

/// Common phase and timing slope (in samples) of pilot estimates `h` against the reference
/// `g`, starting from `prev`: h_k ~ g_k e^{j(phi + 2 pi (k - 852) tau / N)}.
fn estimate_rotation(k: &[usize], h: &[C32], g: &[C32], prev: (f64, f64)) -> (f64, f64) {
    let mut r = prev;
    for _ in 0..2 {
        let z: Vec<C64> = k
            .iter()
            .zip(h.iter().zip(g))
            .map(|(&kk, (hv, gv))| {
                let v = hv * (gv * rot(r, kk)).conj();
                C64::new(v.re as f64, v.im as f64)
            })
            .collect();
        let sum: C64 = z.iter().sum();
        let phi0 = sum.arg();
        // weighted least squares of the residual phase on the carrier index
        let (mut sw, mut sx, mut sy, mut sxx, mut sxy) = (0f64, 0f64, 0f64, 0f64, 0f64);
        for (&kk, zv) in k.iter().zip(&z) {
            let w = zv.norm();
            let x = TAU * (kk as f64 - 852.0) / FFT as f64;
            let a = (zv * C64::from_polar(1.0, -phi0)).arg();
            sw += w;
            sx += w * x;
            sy += w * a;
            sxx += w * x * x;
            sxy += w * x * a;
        }
        let den = sw * sxx - sx * sx;
        if sw <= 0.0 || den.abs() < 1e-12 {
            return (r.0 + phi0, r.1);
        }
        let slope = (sw * sxy - sx * sy) / den;
        let icept = (sy - slope * sx) / sw;
        r = (r.0 + phi0 + icept, r.1 + slope);
    }
    r
}

/// Channel at every carrier from estimates at the carriers `k` (ascending): the linear phase is
/// taken out, the rest interpolated linearly, the phase put back.
/// The channel on every carrier from the P2 pilots (every third carrier): the least-squares
/// estimate for echoes spread evenly over a range of delays, with a little for anything else.
/// The narrowest range that explains the pilots is used, so a channel with short echoes, the
/// usual case, is averaged over many pilots, and one with long echoes keeps them.
#[derive(Default)]
struct Smoother {
    /// Range (samples either way), noise step (3 dB), weights [carrier][pilot].
    made: Vec<(usize, i32, Vec<Vec<f32>>)>,
}

impl Smoother {
    /// Beyond +-341 samples the pilots cannot tell one delay from another.
    const RANGES: [usize; 3] = [32, 128, 320];

    /// `gp`: the channel at the pilots; `rel`: their noise against the channel's power.
    fn run(&mut self, gp: &[C32], rel: f64) -> Vec<C32> {
        let n = gp.len();
        let q = (rel.max(1e-7).log10() * 10.0 / 3.0).round() as i32;
        // the mean delay out, so that the echoes lie around 0
        let mut acc = C64::new(0.0, 0.0);
        for w in gp.windows(2) {
            let v = w[1] * w[0].conj();
            acc += C64::new(v.re as f64, v.im as f64);
        }
        let step = acc.arg() / 3.0;
        let der: Vec<C32> = gp
            .iter()
            .enumerate()
            .map(|(i, v)| v * C32::from_polar(1.0, (-step * (3 * i) as f64) as f32))
            .collect();
        let power = der.iter().map(|v| f64::from(v.norm_sqr())).sum::<f64>();
        let near = NEAR.min(n);
        let at = |w: &[Vec<f32>], k: usize| {
            // the pilots around the carrier: the same weights all along the channel
            let first = (k / 3).saturating_sub(near / 2).min(n - near);
            let mut s = ZERO;
            for (v, &a) in der[first..first + near].iter().zip(&w[k - 3 * first]) {
                s += v * a;
            }
            s
        };
        let mut use_ = 0;
        for half in Self::RANGES {
            use_ = match self.made.iter().position(|m| m.0 == half && m.1 == q) {
                Some(i) => i,
                None => {
                    if self.made.len() >= 12 {
                        self.made.remove(0);
                    }
                    let noise = 10f64.powf(f64::from(q) * 0.3);
                    self.made.push((half, q, weights(near, half, noise)));
                    self.made.len() - 1
                }
            };
            // what is left at the pilots should be their noise and no more
            let w = &self.made[use_].2;
            let left: f64 = (0..n)
                .map(|i| f64::from((der[i] - at(w, 3 * i)).norm_sqr()))
                .sum();
            if left <= 1.1 * rel * power {
                break;
            }
        }
        let w = &self.made[use_].2;
        (0..K_TOTAL)
            .map(|k| at(w, k) * C32::from_polar(1.0, (step * k as f64) as f32))
            .collect()
    }
}

/// Pilots a carrier's estimate is made of.
const NEAR: usize = 64;

/// Weights of `n` pilots for every carrier among them: delays even over +-`half` samples, and
/// up to +-300 at a level under the noise.
fn weights(n: usize, half: usize, noise: f64) -> Vec<Vec<f32>> {
    let half = half as f64;
    let sinc = |x: f64| {
        let p = std::f64::consts::PI * x;
        if p.abs() < 1e-9 {
            1.0
        } else {
            p.sin() / p
        }
    };
    // (what falls outside is trusted at a level under the noise only)
    let rest = (0.1 * noise).min(0.02);
    let r = |d: f64| {
        (1.0 - rest) * sinc(2.0 * half * d / FFT as f64) + rest * sinc(600.0 * d / FFT as f64)
    };
    // R + noise = L L^T
    let mut l = vec![vec![0f64; n]; n];
    for i in 0..n {
        for j in 0..=i {
            let mut s = r(3.0 * (i - j) as f64) + if i == j { noise } else { 0.0 };
            let (a, b) = l.split_at(i);
            let (li, lj) = (&b[0], if j == i { &b[0] } else { &a[j] });
            for m in 0..j {
                s -= li[m] * lj[m];
            }
            l[i][j] = if i == j {
                s.max(1e-12).sqrt()
            } else {
                s / l[j][j]
            };
        }
    }
    (0..3 * n)
        .map(|k| {
            let mut x: Vec<f64> = (0..n).map(|i| r(k as f64 - 3.0 * i as f64)).collect();
            for i in 0..n {
                let s: f64 = l[i][..i].iter().zip(&x[..i]).map(|(a, b)| a * b).sum();
                x[i] = (x[i] - s) / l[i][i];
            }
            for i in (0..n).rev() {
                x[i] /= l[i][i];
                let v = x[i];
                for j in 0..i {
                    x[j] -= l[i][j] * v;
                }
            }
            x.iter().map(|&v| v as f32).collect()
        })
        .collect()
}

/// Native OFDM sample rate of a DVB-T2 channel: 64/7 Msps at 8 MHz, scaled with the bandwidth;
/// 1.7 MHz is 131/71 Msps (EN 302 755 table 65).
pub fn native_rate_hz(bw_mhz: f64) -> f64 {
    if (bw_mhz - 1.7).abs() < 1e-9 {
        131e6 / 71.0
    } else {
        bw_mhz * 8e6 / 7.0
    }
}

/// Net TS bit rate of a configuration at native rate `fs`.
pub fn net_bitrate(c: &Cfg, fs: f64) -> f64 {
    let fec = crate::fec::PlpFec {
        rate: c.plp_cod,
        modulation: c.plp_mod,
        rotation: false,
    };
    let frame_sec = (P1_LEN + (N_P2 + c.data_symbols) * (FFT + c.guard_samples())) as f64 / fs;
    c.fec_blocks as f64 * (fec.k_bch() - 80) as f64 / frame_sec
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gen::{default_cfg, Generator};

    fn lcg(s: &mut u64) -> f64 {
        *s = s
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((*s >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }

    fn gauss(s: &mut u64) -> f64 {
        let (u1, u2) = (lcg(s), lcg(s));
        (-2.0 * u1.ln()).sqrt() * (TAU * u2).cos()
    }

    pub(crate) fn test_ts(n: usize) -> Vec<u8> {
        let mut s = 99u32;
        let mut out = Vec::with_capacity(n * 188);
        for i in 0..n {
            out.extend_from_slice(&[0x47, 0x01, 0x00, 0x10 | (i as u8 & 15)]);
            for _ in 4..188 {
                s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                out.push((s >> 24) as u8);
            }
        }
        out
    }

    pub(crate) struct Channel {
        pub cfo: f64, // cycles per sample
        pub snr_db: f64,
        pub ppm: f64, // sample clock error
        pub echo: Option<(usize, C32)>,
        pub lead: usize, // noise samples before the signal
    }

    pub(crate) fn make_signal(cfg: &Cfg, frames: usize, ch: &Channel) -> (Vec<C32>, Vec<u8>) {
        let mut g = Generator::new(cfg).expect("generator");
        let fb = g.frame_bytes();
        let ts = test_ts(fb * frames / 188 + 2);
        let mut x = vec![ZERO; ch.lead];
        for f in 0..frames {
            x.extend(g.frame_iq(&ts[f * fb..(f + 1) * fb]));
        }
        x.extend(vec![ZERO; 20000]);
        if let Some((d, a)) = ch.echo {
            for i in (d..x.len()).rev() {
                let e = x[i - d] * a;
                x[i] += e;
            }
        }
        if ch.ppm != 0.0 {
            // windowed-sinc resampling to a clock that is off by ppm
            let step = 1.0 + ch.ppm * 1e-6;
            let n = ((x.len() as f64 - 40.0) / step) as usize;
            let mut y = Vec::with_capacity(n);
            for i in 0..n {
                let t = 20.0 + i as f64 * step;
                let c = t.floor() as i64;
                let mut acc = C32::new(0.0, 0.0);
                for j in -16..=16i64 {
                    let u = t - (c + j) as f64;
                    let w = 0.5 + 0.5 * (std::f64::consts::PI * u / 17.0).cos();
                    let s = if u.abs() < 1e-9 {
                        1.0
                    } else {
                        (std::f64::consts::PI * u).sin() / (std::f64::consts::PI * u)
                    };
                    acc += x[(c + j) as usize] * (s * w) as f32;
                }
                y.push(acc);
            }
            x = y;
        }
        let mut s = 12345u64;
        let p_sig = 1.0;
        let sd = (p_sig / 10f64.powf(ch.snr_db / 10.0) / 2.0).sqrt();
        for (i, v) in x.iter_mut().enumerate() {
            let ph = TAU * (ch.cfo * i as f64).fract();
            *v = *v * C32::from_polar(1.0, ph as f32)
                + C32::new((sd * gauss(&mut s)) as f32, (sd * gauss(&mut s)) as f32);
        }
        (x, ts)
    }

    pub(crate) fn run(cfg: &Cfg, frames: usize, ch: &Channel) -> (T2Status, usize) {
        let (x, ts) = make_signal(cfg, frames, ch);
        let mut rx = Dvbt2Receiver::new(2.0);
        let mut out = Vec::new();
        for chunk in x.chunks(10000) {
            rx.feed(chunk);
            rx.take_packets(&mut out);
        }
        let st = rx.status();
        // the output is a run of the input packets
        assert!(out.len() % 188 == 0);
        if out.len() >= 188 {
            let input: std::collections::HashSet<&[u8]> = ts.chunks(188).collect();
            let good = out.chunks(188).filter(|p| input.contains(p)).count();
            return (st, good);
        }
        (st, 0)
    }

    /// Through a radio: up to the radio rate, tuned `offset` above the channel, then back down
    /// with the front end.
    fn run_radio(bw: f64, radio_rate: f64, cfg: &Cfg, frames: usize) -> T2Status {
        use crate::frontend::{Resampler, T2FrontEnd};
        let native = native_rate_hz(bw);
        let (x, _ts) = make_signal(
            cfg,
            frames,
            &Channel {
                cfo: 0.0,
                snr_db: 30.0,
                ppm: 0.0,
                echo: None,
                lead: 4000,
            },
        );
        let mut up = Vec::new();
        Resampler::new(native, radio_rate, native * 0.45).process(&x, &mut up);
        let offset = 1.75e6;
        for (n, v) in up.iter_mut().enumerate() {
            *v *= C32::from_polar(
                1.0,
                (-TAU * (offset * n as f64 / radio_rate).fract()) as f32,
            );
        }
        let hb = 1705.0 * native / 2048.0 / 2.0;
        let mut fe = T2FrontEnd::new(radio_rate, native, hb, offset);
        let mut rx = Dvbt2Receiver::new(bw);
        let mut nat = Vec::new();
        for c in up.chunks(50000) {
            nat.clear();
            fe.process(c, &mut nat);
            rx.feed(&nat);
        }
        rx.status()
    }

    #[test]
    fn through_a_radio_at_1_7_and_2_mhz() {
        let cfg = default_cfg(1, 2, 2, 24);
        for (bw, radio) in [(1.7, 8e6), (2.0, 4.0 * 16e6 / 7.0)] {
            let st = run_radio(bw, radio, &cfg, 5);
            assert_eq!(st.cfg.as_ref(), Some(&cfg), "{bw}: {st:?}");
            assert_eq!(st.bad_blocks, 0, "{bw}: {st:?}");
            assert!(st.packets_out > 100, "{bw}: {st:?}");
            assert!(st.snr_db > 20.0, "{bw}: {st:?}");
        }
    }

    #[test]
    fn clean_signal() {
        let cfg = default_cfg(1, 2, 2, 30);
        let (st, good) = run(
            &cfg,
            6,
            &Channel {
                cfo: 0.0,
                snr_db: 40.0,
                ppm: 0.0,
                echo: None,
                lead: 7777,
            },
        );
        assert_eq!(st.cfg.as_ref(), Some(&cfg), "{st:?}");
        assert_eq!(st.bad_blocks, 0, "{st:?}");
        assert!(good as u64 == st.packets_out && good > 100, "{good} {st:?}");
    }

    /// A frame that ends on a packet boundary leaves its last packet waiting for the CRC-8 in
    /// the next frame: the count must not include it until it is sent.
    #[test]
    fn packet_count_is_what_was_sent() {
        // the data bytes of 47 blocks are a multiple of 47, so 4 frames are whole packets
        let mut cfg = default_cfg(2, 2, 2, 100);
        assert!(cfg.fec_blocks >= 47);
        cfg.fec_blocks = 47;
        let frames = 4;
        let fb = Generator::new(&cfg).expect("generator").frame_bytes();
        assert!((fb * frames).is_multiple_of(188));
        let ch = Channel {
            cfo: 0.0,
            snr_db: 40.0,
            ppm: 0.0,
            echo: None,
            lead: 7777,
        };
        let (x, _) = make_signal(&cfg, frames, &ch);
        let mut rx = Dvbt2Receiver::new(2.0);
        let mut out = Vec::new();
        for chunk in x.chunks(10000) {
            rx.feed(chunk);
            rx.take_packets(&mut out);
            assert_eq!(rx.status().packets_out, (out.len() / 188) as u64);
        }
        assert_eq!(rx.status().frames, frames as u64);
        // all but the packet that is still held
        assert_eq!(out.len() / 188, fb * frames / 188 - 1);
    }

    /// Every constellation, code rate and guard interval the tezuka firmware sends, in the
    /// frame it makes in a narrow channel (16 to 24 data symbols, PP4, PP4, PP2, PP1), with and
    /// without time interleaving. A narrow channel is the same samples at a lower rate.
    #[test]
    fn every_firmware_mode() {
        for gi in 0..4u8 {
            for m in 0..4u8 {
                for r in 0..8u8 {
                    let mut cfg = default_cfg(m, r, gi, 16);
                    cfg.pp = [4, 4, 2, 1][gi as usize];
                    cfg.l1_mod = 0;
                    cfg.lite = r > 5;
                    cfg.t2_version = if cfg.lite { 2 } else { 0 };
                    cfg.ti_blocks = usize::from((m + r) % 2 == 1);
                    cfg.fec_blocks = Frame::max_fec_blocks(&cfg).max(1);
                    let ch = Channel {
                        cfo: 0.0,
                        snr_db: 35.0,
                        ppm: 0.0,
                        echo: None,
                        lead: 3000,
                    };
                    let (st, good) = run(&cfg, 3, &ch);
                    assert_eq!(st.cfg.as_ref(), Some(&cfg), "{st:?}");
                    assert_eq!((st.bad_blocks, st.crc_errors), (0, 0), "{st:?}");
                    assert!(good > 0 && good as u64 == st.packets_out, "{good} {st:?}");
                }
            }
        }
    }

    /// In a 62.5 kHz channel the offset can be the whole guard band, 171 carriers (6 kHz).
    #[test]
    fn narrow_channel_far_off_frequency() {
        let cfg = default_cfg(0, 0, 0, 24);
        for carriers in [-165.3, 80.4, 165.3] {
            let ch = Channel {
                cfo: carriers / 2048.0,
                snr_db: 15.0,
                ppm: 0.0,
                echo: None,
                lead: 5000,
            };
            let fs = 0.0625 * 8e6 / 7.0;
            let (x, _) = make_signal(&cfg, 3, &ch);
            let mut rx = Dvbt2Receiver::with_rate(fs);
            rx.feed(&x);
            let st = rx.status();
            assert!(
                st.packets_out > 0 && st.bad_blocks == 0,
                "{carriers}: {st:?}"
            );
            assert!((st.cfo_hz - carriers * fs / 2048.0).abs() < 5.0, "{st:?}");
        }
    }

    /// A transmitter whose clock wanders slowly by 19 Hz, as one was measured, is more than half
    /// a carrier in a 62.5 kHz channel, and up to 0.17 of a carrier within one frame of 1 s.
    #[test]
    fn narrow_channel_with_a_wandering_clock() {
        let fs = native_rate_hz(0.0625);
        for (m, r, snr) in [(3u8, 2u8, 30.0), (3, 1, 28.0), (0, 0, 6.0)] {
            let mut cfg = default_cfg(m, r, 0, 25);
            cfg.pp = 4;
            cfg.fec_blocks = Frame::max_fec_blocks(&cfg);
            let ch = Channel {
                cfo: -12.4 / 2048.0,
                snr_db: snr,
                ppm: 0.0,
                echo: None,
                lead: 5000,
            };
            let (mut x, _) = make_signal(&cfg, 12, &ch);
            let (swing, period) = (9.5, 10.0); // Hz each way, seconds
            for (i, v) in x.iter_mut().enumerate() {
                let a = swing * period * (TAU * i as f64 / fs / period).sin();
                *v *= C32::from_polar(1.0, a as f32);
            }
            let mut rx = Dvbt2Receiver::with_rate(fs);
            for c in x.chunks(5000) {
                rx.feed(c);
            }
            let st = rx.status();
            println!("{} {st:?}", cfg.describe());
            assert_eq!((st.frames, st.bad_blocks), (12, 0), "{st:?}");
            assert_eq!((st.l1_failures, st.reacquisitions), (0, 0), "{st:?}");
        }
    }

    /// In a narrow channel a frame lasts up to 1 s: the level, the channel and the phase all
    /// change within it, and the high code rates of 256-QAM have little to spare.
    #[test]
    fn narrow_channel_that_changes_within_a_frame() {
        let fs = native_rate_hz(0.0625);
        // (GI 1/4 with an echo: the window starts long before the symbol)
        for (what, gi, pp) in [
            ("level", 0, 4),
            ("echo", 0, 4),
            ("phase", 0, 4),
            ("echo", 3, 1),
        ] {
            let mut cfg = default_cfg(3, 4, gi, 25);
            cfg.pp = pp;
            cfg.fec_blocks = Frame::max_fec_blocks(&cfg);
            let ch = Channel {
                cfo: 0.2 / 2048.0,
                snr_db: 28.0,
                ppm: 0.0,
                echo: None,
                lead: 5000,
            };
            let (clean, _) = make_signal(&cfg, 6, &ch);
            let (mut seed, mut phase) = (777u64, 0f64);
            let x: Vec<C32> = (0..clean.len())
                .map(|i| {
                    let slow = (TAU * i as f64 / fs / 4.0).sin();
                    match what {
                        "level" => clean[i] * 10f64.powf(slow / 20.0) as f32,
                        "echo" => clean[i] + clean[i.max(6) - 6] * (0.1 * slow) as f32,
                        _ => {
                            // an oscillator with a line 0.05 Hz wide
                            phase += gauss(&mut seed) * (TAU * 0.05 / fs).sqrt();
                            clean[i] * C32::from_polar(1.0, phase as f32)
                        }
                    }
                })
                .collect();
            let mut rx = Dvbt2Receiver::with_rate(fs);
            for c in x.chunks(5000) {
                rx.feed(c);
            }
            let st = rx.status();
            println!("{what} {} {st:?}", cfg.describe());
            assert_eq!((st.frames, st.bad_blocks), (6, 0), "{what} {st:?}");
        }
    }

    /// Signals near the limit. With min-sum check nodes, a max-log demapper and a channel
    /// estimate that is only interpolated, most blocks of these were lost.
    #[test]
    fn weak_signals() {
        for (modulation, rate, snr_db) in [(3, 0, 13.4), (2, 5, 16.4), (3, 5, 21.7)] {
            let cfg = default_cfg(modulation, rate, 0, 21);
            let ch = Channel {
                cfo: 0.3 / 2048.0,
                snr_db,
                ppm: 0.0,
                echo: None,
                lead: 3000,
            };
            let (st, _) = run(&cfg, 12, &ch);
            assert_eq!(st.cfg.as_ref(), Some(&cfg), "{st:?}");
            assert!(st.blocks > 150, "{st:?}");
            assert!(st.bad_blocks * 20 <= st.blocks, "{snr_db} dB: {st:?}");
        }
    }

    /// The channel estimate must not average echoes away, however late they are.
    #[test]
    fn long_echoes() {
        for (gi, delay) in [(0, 50), (1, 110), (2, 230), (3, 330)] {
            let cfg = default_cfg(2, 2, gi, 20);
            let ch = Channel {
                cfo: 0.0,
                snr_db: 28.0,
                ppm: 0.0,
                echo: Some((delay, C32::new(0.35, -0.3))),
                lead: 3000,
            };
            let (st, _) = run(&cfg, 5, &ch);
            assert_eq!(st.cfg.as_ref(), Some(&cfg), "{st:?}");
            assert!(st.blocks > 50, "{st:?}");
            assert_eq!(st.bad_blocks, 0, "echo after {delay}: {st:?}");
        }
    }

    #[test]
    fn offset_noise_clock_and_echo() {
        let cfg = default_cfg(1, 2, 2, 30);
        let ch = Channel {
            cfo: 5.37 / 2048.0,
            snr_db: 20.0,
            ppm: 25.0,
            echo: Some((7, C32::new(0.3, 0.2))),
            lead: 5000,
        };
        let (st, good) = run(&cfg, 8, &ch);
        assert_eq!(st.cfg.as_ref(), Some(&cfg), "{st:?}");
        assert_eq!(st.bad_blocks, 0, "{st:?}");
        assert!(good as u64 == st.packets_out && good > 100, "{good} {st:?}");
        assert!(
            (st.cfo_hz - 5.37 / 2048.0 * native_rate_hz(2.0)).abs() < 50.0,
            "{st:?}"
        );
    }
}

#[cfg(test)]
mod sweep {
    use super::tests::*;
    use crate::gen::default_cfg;
    use rustfft::num_complex::Complex32 as C32;

    #[test]
    #[ignore]
    fn sweep() {
        for (m, r, gi, rot, snr, cfo, ppm, echo) in [
            (0u8, 2u8, 0u8, false, 8.0, -40.3, -30.0, None),
            (
                0,
                0,
                3,
                false,
                4.0,
                12.6,
                30.0,
                Some((30usize, C32::new(-0.4, 0.3))),
            ),
            (1, 2, 1, false, 14.0, 3.2, 10.0, None),
            (
                2,
                3,
                2,
                false,
                22.0,
                -7.7,
                -20.0,
                Some((5, C32::new(0.2, 0.0))),
            ),
            (3, 2, 2, true, 28.0, 1.1, 5.0, None),
            (3, 4, 0, false, 32.0, 0.4, 2.0, None),
            (1, 2, 2, false, 9.0, 0.0, 0.0, None),
        ] {
            let mut cfg = default_cfg(m, r, gi, 40);
            cfg.plp_rotation = rot;
            let ch = Channel {
                cfo: cfo / 2048.0,
                snr_db: snr,
                ppm,
                echo,
                lead: 3000,
            };
            let (st, good) = run(&cfg, 12, &ch);
            println!(
                "{} snr {snr} cfo {cfo} ppm {ppm}: locked {} frames {} bad blocks {}/{} pkts {} good {} snr est {:.1} it/blk {:.1} l1fail {} reacq {}",
                cfg.describe(), st.cfg.is_some(), st.frames, st.bad_blocks, st.blocks, st.packets_out, good, st.snr_db,
                st.ldpc_iterations as f64 / st.blocks.max(1) as f64, st.l1_failures, st.reacquisitions
            );
        }
    }
}

#[cfg(test)]
mod speed {
    use super::tests::*;
    use super::*;
    use crate::gen::default_cfg;

    #[test]
    #[ignore]
    fn speed() {
        for (m, r, snr) in [(0u8, 2u8, 30.0), (1, 2, 30.0), (3, 2, 32.0), (1, 2, 11.0)] {
            let cfg = default_cfg(m, r, 2, 60);
            let ch = Channel {
                cfo: 0.3 / 2048.0,
                snr_db: snr,
                ppm: 0.0,
                echo: None,
                lead: 1000,
            };
            let (x, _ts) = make_signal(&cfg, 10, &ch);
            let mut rx = Dvbt2Receiver::new(2.0);
            let t = std::time::Instant::now();
            for c in x.chunks(20000) {
                rx.feed(c);
            }
            let el = t.elapsed().as_secs_f64();
            let sig = x.len() as f64 / native_rate_hz(2.0);
            let st = rx.status();
            println!("{} snr {snr}: {:.2} s for {:.2} s of 2 MHz signal ({:.1}x real time), {:.1} Mbit/s, bad {}/{}",
                cfg.describe(), el, sig, sig / el, st.net_bitrate / 1e6, st.bad_blocks, st.blocks);
        }
    }
}

#[cfg(test)]
mod speed2 {
    use crate::back::BackEnd;
    use crate::gen::{default_cfg, Generator};
    #[test]
    #[ignore]
    fn backend_speed() {
        for (m, noise) in [(3u8, 0.0005f32), (1, 0.001), (1, 0.035)] {
            let cfg = default_cfg(m, 2, 2, 60);
            let mut g = Generator::new(&cfg).expect("generator");
            let fb = g.frame_bytes();
            let ts = super::tests::test_ts(fb * 10 / 188 + 2);
            let mut s = 1u32;
            let frames: Vec<Vec<_>> = (0..10)
                .map(|f| {
                    let mut c = g.frame_cells(&ts[f * fb..(f + 1) * fb]);
                    for v in c.iter_mut() {
                        s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                        let a = (s >> 8) as f32 / 16777216.0 - 0.5;
                        s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                        let b = (s >> 8) as f32 / 16777216.0 - 0.5;
                        v.re += a * (noise * 24.0).sqrt();
                        v.im += b * (noise * 24.0).sqrt();
                    }
                    c
                })
                .collect();
            let mut be = BackEnd::new(&cfg).expect("back end");
            let n0 = vec![noise.max(0.001); frames[0].len()];
            let t = std::time::Instant::now();
            let mut out = Vec::new();
            let mut it = 0;
            let mut bad = 0;
            for f in &frames {
                let st = be.decode_frame(f, &n0, &mut out);
                it += st.ldpc_iterations;
                bad += st.bad_blocks;
            }
            println!(
                "{}: back end {:.3} s for 10 frames ({} blocks), it {} bad {}",
                cfg.describe(),
                t.elapsed().as_secs_f64(),
                cfg.fec_blocks * 10,
                it,
                bad
            );
        }
    }
}
