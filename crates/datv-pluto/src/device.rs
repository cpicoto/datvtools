// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! The radio: an AD936x transceiver behind `iiod`.
//!
//! One connection sets the radio up and watches it, another carries the samples. The transmitter
//! is never touched, but it shares its sample rate with the receiver. So:
//!
//! - A board with the WW7ATS DVB-T firmware that is on the air is left alone when receiving needs
//!   another rate. (Other firmware leaves the transmitter's oscillator on all the time, so there
//!   is no telling.)
//! - What was changed is put back at the end, unless another program has changed the rate since.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::iiod::{Context, Iiod, PlutoError};

const PHY: &str = "ad9361-phy";
const ADC: &str = "cf-ad9361-lpc";
/// Samples in a buffer: 29 ms at 4.57 Msps.
pub const BUFFER_SAMPLES: usize = 131_072;
/// Bytes of one I/Q sample.
const SAMPLE: usize = 4;
/// Buffers the radio keeps while the network is busy: 0.5 s at 4.57 Msps. The second number is
/// what it uses by itself, for a radio short of memory.
const RADIO_BUFFERS: [u32; 2] = [16, 4];
/// Buffers that wait for the DSP thread at most: 3.7 s at 4.57 Msps, 64 MiB.
const QUEUED_BUFFERS: usize = 128;
/// The stream that ends frees the radio a little later.
const BUSY_FOR: Duration = Duration::from_secs(3);
/// Without its FIR filter the transceiver runs from 25/12 MHz up.
const RATE_ANY_FILTER: &str = "3072000";
/// The transmitter is off or as good as off at this gain (dB) and below.
const TX_MUTED_DB: f64 = -80.0;
/// The converter's status, through the debug attribute for its registers.
const STATUS_REGISTER: &str = "0x80000088";
const OVERFLOW: u32 = 4;

/// What the radio is set to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tune {
    pub freq_hz: u64,
    pub rate_hz: u32,
    /// Width of the analog filter.
    pub filter_hz: u32,
    /// `None`: the radio's own control.
    pub gain_db: Option<f64>,
}

/// A radio that answers.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct PlutoInfo {
    pub serial: String,
    pub name: String,
    /// Where it answers.
    pub bus: String,
    pub firmware: String,
}

impl PlutoInfo {
    fn new(address: &str, c: &Context) -> Self {
        let or = |v: &str, other: &str| if v.is_empty() { other } else { v }.to_owned();
        Self {
            serial: c.attribute("hw_serial").to_owned(),
            name: or(c.attribute("hw_model"), "Pluto"),
            bus: address.to_owned(),
            firmware: c.attribute("fw_version").to_owned(),
        }
    }
}

/// The radio at `address`, if there is one.
pub fn probe(address: &str) -> Result<Option<PlutoInfo>, PlutoError> {
    let mut link = match Iiod::connect(address) {
        Err(PlutoError::NotFound(why)) => {
            tracing::info!("{why}");
            return Ok(None);
        }
        l => l?,
    };
    let c = link.context()?;
    Ok(c.device(PHY).map(|_| PlutoInfo::new(address, &c)))
}

/// The radio's settings.
pub struct Pluto {
    address: String,
    link: Iiod,
    info: PlutoInfo,
    phy: String,
    adc: String,
    /// The receiver's channel of the transceiver.
    channel: String,
    mask: String,
    /// The transmitters' channels of the transceiver.
    transmitters: Vec<String>,
    /// The converter has a rate of its own to set.
    adc_rate: bool,
    /// What was there before, in the order it was changed.
    before: Vec<(String, String)>,
    /// The sample rate set, as the radio reports it.
    rate: Option<String>,
}

impl Pluto {
    /// `input`: 1 or 2, the receiver used.
    pub fn open(address: &str, input: u8) -> Result<Self, PlutoError> {
        let mut link = Iiod::connect(address)?;
        let c = link.context()?;
        let info = PlutoInfo::new(address, &c);
        let missing = |d: &str| {
            PlutoError::NotFound(format!(
                "{} at {address} has no {d}, so it is no Pluto",
                info.name
            ))
        };
        let phy = c.device(PHY).ok_or_else(|| missing(PHY))?;
        let adc = c.device(ADC).ok_or_else(|| missing(ADC))?;
        let first = 2 * usize::from(input.max(1) - 1);
        let channel = format!("voltage{}", input.max(1) - 1);
        let mut words = vec![0u32; adc.channels.len().div_ceil(32)];
        for k in [first, first + 1] {
            let id = format!("voltage{k}");
            let found = adc.channels.iter().position(|c| c.id == id && !c.output);
            let (Some(bit), Some(_)) = (found, phy.channel(&channel, false)) else {
                return Err(PlutoError::Settings(format!(
                    "{} at {address} has no receiver {input}",
                    info.name
                )));
            };
            let format = adc.channels[bit].scan.as_ref().map_or("", |s| s.1.as_str());
            if !format.eq_ignore_ascii_case("le:s12/16>>0") {
                return Err(PlutoError::NotFound(format!(
                    "{} at {address} sends samples of a format not known: {format:?}",
                    info.name
                )));
            }
            words[bit / 32] |= 1 << (bit % 32);
        }
        let mask = words.iter().rev().map(|w| format!("{w:08x}")).collect();
        Ok(Self {
            address: address.to_owned(),
            phy: phy.id.clone(),
            adc: adc.id.clone(),
            transmitters: ["voltage0", "voltage1"]
                .into_iter()
                .filter(|c| phy.channel(c, true).is_some())
                .map(String::from)
                .collect(),
            adc_rate: adc.has("voltage0", "sampling_frequency"),
            channel,
            mask,
            before: Vec::new(),
            rate: None,
            link,
            info,
        })
    }

    pub fn info(&self) -> &PlutoInfo {
        &self.info
    }

    fn get(&mut self, target: &str) -> Result<String, PlutoError> {
        self.link.read(target)
    }

    /// Sets an attribute that has another value, and remembers the one it had.
    fn set(&mut self, target: &str, value: &str) -> Result<(), PlutoError> {
        let old = self.get(target)?;
        if old == value {
            return Ok(());
        }
        self.link.write(target, value)?;
        self.remember(target, old);
        Ok(())
    }

    fn remember(&mut self, target: &str, old: String) {
        if !self.before.iter().any(|(t, _)| t == target) {
            self.before.push((target.to_owned(), old));
        }
    }

    fn in_use(&self) -> PlutoError {
        PlutoError::NotFound(format!(
            "{} at {} is in use by another program",
            self.info.name, self.address
        ))
    }

    /// Waits a moment for another program to let go of the samples (one that has just ended may
    /// still have them), and fails if it does not. Nothing of the radio may be changed before.
    fn wait_until_free(&self) -> Result<(), PlutoError> {
        let mut link = Iiod::connect(&self.address)?;
        let since = Instant::now();
        while link.in_use(&self.adc, BUFFER_SAMPLES, &self.mask)? {
            if since.elapsed() > BUSY_FOR {
                return Err(self.in_use());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }

    fn rate_target(&self) -> String {
        format!("{} INPUT voltage0 sampling_frequency", self.phy)
    }

    /// Whether the DVB-T firmware is transmitting: it turns the oscillator off and the gain down
    /// when it is not. An error if the radio does not say: then its rate must not be changed.
    fn on_the_air(&mut self) -> Result<bool, PlutoError> {
        if !self.info.firmware.contains("dvbt") {
            return Ok(false);
        }
        let off = format!("{} OUTPUT altvoltage1 powerdown", self.phy);
        if self.get(&off)? != "0" {
            return Ok(false);
        }
        for c in self.transmitters.clone() {
            let gain = self.get(&format!("{} OUTPUT {c} hardwaregain", self.phy))?;
            if decibels(&gain).is_none_or(|g| g > TX_MUTED_DB) {
                return Ok(true);
            }
        }
        Ok(self.transmitters.is_empty())
    }

    fn set_rate(&mut self, rate_hz: u32) -> Result<(), PlutoError> {
        self.rate = None;
        let target = self.rate_target();
        let fir = format!("{} INPUT voltage0 filter_fir_en", self.phy);
        let filtered = self.get(&fir).is_ok_and(|v| v == "1");
        let now = self.get(&target)?;
        if filtered || !same_rate(&now, rate_hz) {
            if self.on_the_air()? {
                return Err(PlutoError::NotFound(format!(
                    "{} at {} is transmitting, and receiving would change the sample rate it \
                     transmits with ({now} to {rate_hz}): stop the transmitter first",
                    self.info.name, self.address
                )));
            }
            if filtered {
                // it cannot be turned off at the lowest rates
                self.set(&target, RATE_ANY_FILTER)?;
                self.set(&fir, "0")?;
            }
            self.set(&target, &rate_hz.to_string())?;
        }
        if self.adc_rate {
            let adc = format!("{} INPUT voltage0 sampling_frequency", self.adc);
            if !self.get(&adc).is_ok_and(|v| same_rate(&v, rate_hz)) {
                // this one takes only the exact rate of the transceiver, or an eighth of it
                let exact = self.get(&target)?;
                self.set(&adc, &exact)?;
            }
        }
        let got = self.get(&target)?;
        if !same_rate(&got, rate_hz) {
            return Err(PlutoError::Settings(format!(
                "the radio set a sample rate of {got} in place of {rate_hz}"
            )));
        }
        self.rate = Some(got);
        Ok(())
    }

    /// Sets the receiver up. The samples must not be running.
    pub fn apply(&mut self, t: &Tune) -> Result<(), PlutoError> {
        let (phy, channel) = (self.phy.clone(), self.channel.clone());
        self.set_rate(t.rate_hz)?;
        self.set(
            &format!("{phy} INPUT voltage0 rf_bandwidth"),
            &t.filter_hz.to_string(),
        )?;
        self.set(
            &format!("{phy} OUTPUT altvoltage0 frequency"), // the receiver's oscillator
            &t.freq_hz.to_string(),
        )
        .map_err(|e| match e {
            PlutoError::Refused { .. } => PlutoError::Settings(format!(
                "this radio does not tune to {:.4} MHz",
                t.freq_hz as f64 / 1e6
            )),
            e => e,
        })?;
        let off = format!("{phy} OUTPUT altvoltage0 powerdown");
        if self.get(&off).is_ok_and(|v| v == "1") {
            self.set(&off, "0")?;
        }
        let mode = if t.gain_db.is_some() {
            "manual"
        } else {
            "slow_attack"
        };
        let mode_target = format!("{phy} INPUT {channel} gain_control_mode");
        let target = format!("{phy} INPUT {channel} hardwaregain");
        if t.gain_db.is_none() && self.get(&mode_target)? == "manual" {
            // the radio's own control will change it; put back after the mode
            let gain = self.get(&target)?;
            self.remember(&target, gain);
        }
        self.set(&mode_target, mode)?;
        if let Some(g) = t.gain_db {
            self.set(&target, &format!("{g:.0}")).map_err(|e| match e {
                PlutoError::Refused { .. } => {
                    PlutoError::Settings(format!("this radio has no gain of {g:.0} dB here"))
                }
                e => e,
            })?;
        }
        Ok(())
    }

    /// The receiver's gain now, dB.
    pub fn gain_db(&mut self) -> Result<f64, PlutoError> {
        let v = self.get(&format!("{} INPUT {} hardwaregain", self.phy, self.channel))?;
        decibels(&v).ok_or_else(|| PlutoError::Settings(format!("no gain: {v}")))
    }

    /// The sample rate now, if it is no longer the one that was set.
    fn other_rate(&mut self) -> Result<Option<String>, PlutoError> {
        let now = self.get(&self.rate_target())?;
        Ok((self.rate.as_ref() != Some(&now)).then_some(now))
    }

    /// Whether samples were lost in the radio since the last call, because the network did not
    /// take them. False on a radio that does not say.
    fn overflowed(&mut self) -> Result<bool, PlutoError> {
        let register = format!("{} DEBUG direct_reg_access", self.adc);
        let status = match self
            .link
            .write(&register, STATUS_REGISTER)
            .and_then(|()| self.link.read(&register))
        {
            Err(PlutoError::Refused { .. }) => return Ok(false),
            v => v?,
        };
        let Some(bits) = number(&status).filter(|&b| b != 0) else {
            return Ok(false);
        };
        // written back, they are cleared
        self.link
            .write(&register, &format!("{STATUS_REGISTER} {bits:#x}"))?;
        Ok(bits & OVERFLOW != 0)
    }

    /// Puts back what was changed.
    fn restore(&mut self) {
        let before = std::mem::take(&mut self.before);
        let taken_over = self.rate.is_some() && !matches!(self.other_rate(), Ok(None));
        if before.is_empty() || taken_over {
            return;
        }
        // the gain belongs to its mode: it goes before the mode changes back
        for (target, value) in before.iter().rev() {
            let value = value.split_whitespace().next().unwrap_or("");
            if let Err(e) = self.link.write(target, value) {
                tracing::debug!("not put back: {e}");
            }
        }
    }
}

impl Drop for Pluto {
    fn drop(&mut self) {
        self.restore();
    }
}

/// `71.000000 dB`.
fn decibels(s: &str) -> Option<f64> {
    s.split_whitespace().next()?.parse().ok()
}

fn number(s: &str) -> Option<u32> {
    match s.strip_prefix("0x") {
        Some(h) => u32::from_str_radix(h, 16).ok(),
        None => s.parse().ok(),
    }
}

/// The radio rounds a rate by a few Hz.
fn same_rate(got: &str, rate_hz: u32) -> bool {
    got.parse::<f64>()
        .is_ok_and(|g| (g - f64::from(rate_hz)).abs() <= 5e-6 * f64::from(rate_hz))
}

/// What the threads of a running radio share.
struct Shared {
    stop: AtomicBool,
    /// Buffers the PC did not take in time, and overflows of the radio.
    lost: AtomicU64,
    /// Lost samples do not count: they do no harm to a scan.
    uncounted: AtomicBool,
    /// Bits of the gain in dB.
    gain: AtomicU64,
    failure: Mutex<Option<String>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn fail(&self, why: String) {
        lock(&self.failure).get_or_insert(why);
        self.stop.store(true, Ordering::Relaxed);
    }

    fn lose(&self) {
        if !self.uncounted.load(Ordering::Relaxed) {
            self.lost.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// A radio that sends samples.
pub struct Running {
    radio: Pluto,
    shared: Arc<Shared>,
    rx: Receiver<Vec<u8>>,
    stream: Option<JoinHandle<()>>,
    looked: Instant,
    /// Buffers handed on since the radio was asked for an overflow.
    unchecked: u32,
    /// Buffers between two such questions, half of those the radio keeps. It overflows when they
    /// are all full, and sends them first: so an overflow is known before the first sample after
    /// the gap is handed on, and a recording ends before it.
    check_every: u32,
}

/// How often the gain and the state of the radio are read.
const LOOK_EVERY: Duration = Duration::from_millis(500);

impl Running {
    /// `scan`: samples may be lost without harm.
    pub fn start(mut radio: Pluto, tune: &Tune, scan: bool) -> Result<Self, PlutoError> {
        radio.wait_until_free()?;
        radio.apply(tune)?;
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            lost: AtomicU64::new(0),
            uncounted: AtomicBool::new(scan),
            gain: AtomicU64::new(f64::NAN.to_bits()),
            failure: Mutex::new(None),
        });
        let (stream, rx, buffers) = stream(&mut radio, &shared)?;
        let mut running = Self {
            radio,
            shared,
            rx,
            stream: Some(stream),
            looked: Instant::now(),
            unchecked: 0,
            check_every: buffers / 2,
        };
        running.look()?;
        Ok(running)
    }

    /// Sets the radio up anew.
    pub fn retune(&mut self, tune: &Tune, scan: bool) -> Result<(), PlutoError> {
        self.halt();
        self.shared.stop.store(false, Ordering::Relaxed);
        self.shared.uncounted.store(scan, Ordering::Relaxed);
        self.radio.apply(tune)?;
        let (stream, rx, buffers) = stream(&mut self.radio, &self.shared)?;
        self.stream = Some(stream);
        self.rx = rx;
        self.unchecked = 0;
        self.check_every = buffers / 2;
        Ok(())
    }

    fn halt(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.stream.take() {
            let _ = t.join();
        }
    }

    pub fn info(&self) -> &PlutoInfo {
        self.radio.info()
    }

    /// Counts an overflow of the radio.
    fn check_overflow(&mut self) -> Result<(), PlutoError> {
        self.unchecked = 0;
        if self.radio.overflowed()? {
            self.shared.lose();
        }
        Ok(())
    }

    /// Reads the gain, the overflow and whether the radio is still set up as it was.
    fn look(&mut self) -> Result<(), PlutoError> {
        self.looked = Instant::now();
        let gain = self.radio.gain_db()?;
        self.shared.gain.store(gain.to_bits(), Ordering::Relaxed);
        self.check_overflow()?;
        if let Some(now) = self.radio.other_rate()? {
            return Err(PlutoError::NotFound(format!(
                "another program changed the sample rate of the radio to {now}; its transmitter \
                 uses the same one"
            )));
        }
        Ok(())
    }

    /// The next buffer of signed 16-bit I/Q; `None`: not yet.
    pub fn samples(&mut self) -> Result<Option<Vec<u8>>, String> {
        if self.looked.elapsed() >= LOOK_EVERY {
            self.look().map_err(|e| e.to_string())?;
        }
        match self.rx.recv_timeout(Duration::from_millis(250)) {
            Ok(b) => {
                self.unchecked += 1;
                if self.unchecked >= self.check_every {
                    self.check_overflow().map_err(|e| e.to_string())?;
                }
                Ok(Some(b))
            }
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(lock(&self.shared.failure)
                .clone()
                .unwrap_or_else(|| "the Pluto stopped sending samples".into())),
        }
    }

    /// Buffers lost so far, in the radio or here.
    pub fn lost(&self) -> u64 {
        self.shared.lost.load(Ordering::Relaxed)
    }

    /// What reads the gain from outside, in dB.
    pub fn gain(&self) -> impl Fn() -> Option<f64> + Send + Sync + 'static {
        let shared = self.shared.clone();
        move || {
            let g = f64::from_bits(shared.gain.load(Ordering::Relaxed));
            g.is_finite().then_some(g)
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // before the radio is put back
        self.halt();
    }
}

/// The thread that reads the samples, what it hands on, and how many buffers the radio keeps.
type Stream = (JoinHandle<()>, Receiver<Vec<u8>>, u32);

/// Starts the samples, on a connection and a thread of their own.
fn stream(radio: &mut Pluto, shared: &Arc<Shared>) -> Result<Stream, PlutoError> {
    let mut link = Iiod::connect(&radio.address)?;
    let (adc, mask) = (radio.adc.clone(), radio.mask.clone());
    let since = Instant::now();
    let mut buffers = RADIO_BUFFERS.into_iter().peekable();
    let mut kept = 0;
    while let Some(&n) = buffers.peek() {
        match link.open(&adc, BUFFER_SAMPLES, &mask, n) {
            Ok(()) => {
                kept = n;
                break;
            }
            Err(e) if e.is_busy() => {
                if since.elapsed() > BUSY_FOR {
                    return Err(radio.in_use());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            // too many buffers, perhaps
            Err(e @ PlutoError::Refused { .. }) => {
                buffers.next();
                if buffers.peek().is_none() {
                    return Err(e);
                }
            }
            // the answer may still come, and would be taken for that to the next command
            Err(e) => return Err(e),
        }
    }
    // what overflowed while nobody read
    radio.overflowed()?;
    let (tx, rx) = sync_channel(QUEUED_BUFFERS);
    let shared = shared.clone();
    let thread = std::thread::Builder::new()
        .name("pluto-rx".into())
        .spawn(move || {
            while !shared.stop.load(Ordering::Relaxed) {
                let mut b = vec![0; BUFFER_SAMPLES * SAMPLE];
                if let Err(e) = link.read_buffer(&adc, &mask, &mut b) {
                    shared.fail(format!("the Pluto stopped sending samples: {e}"));
                    return;
                }
                match tx.try_send(b) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => shared.lose(),
                    Err(TrySendError::Disconnected(_)) => break,
                }
            }
            let _ = link.close(&adc);
        })?;
    Ok((thread, rx, kept))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values() {
        assert_eq!(decibels("71.000000 dB"), Some(71.0));
        assert_eq!(decibels(""), None);
        assert_eq!(
            (number("0x4"), number("12"), number("x")),
            (Some(4), Some(12), None)
        );
        assert!(same_rate("4571427", 4_571_429) && !same_rate("4571000", 4_571_429));
        assert!(!same_rate("", 4_571_429));
    }
}
