// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! A Pluto+ on the loopback interface: the commands of `iiod` 0.26 that a receiver uses, with
//! the devices, attributes and values of a real one (WW7ATS firmware v0.3.24-dvbt.14), and a
//! transmission in the air. Included by the tests of the crate and of the program.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// 16-bit I/Q for a sample rate and a tuning, both in Hz: played in a loop.
pub type Air = Box<dyn Fn(f64, f64) -> Vec<i16> + Send + Sync>;

pub const RATE: &str = "iio:device0 INPUT voltage0 sampling_frequency";
pub const ADC_RATE: &str = "iio:device3 INPUT voltage0 sampling_frequency";
pub const TUNING: &str = "iio:device0 OUTPUT altvoltage0 frequency";
pub const MODE: &str = "iio:device0 INPUT voltage0 gain_control_mode";
pub const GAIN: &str = "iio:device0 INPUT voltage0 hardwaregain";
pub const FIR: &str = "iio:device0 INPUT voltage0 filter_fir_en";
pub const TX_OFF: &str = "iio:device0 OUTPUT altvoltage1 powerdown";
pub const TX_GAIN: &str = "iio:device0 OUTPUT voltage0 hardwaregain";
const REGISTER: &str = "iio:device3 DEBUG direct_reg_access";

pub struct State {
    pub values: BTreeMap<String, String>,
    /// Every attribute written, in order.
    pub written: Vec<(String, String)>,
    /// The status register of the converter.
    pub overflow: u32,
    /// Clients that have the samples open: like `iiod`, it shares them.
    pub open: usize,
    /// Hang up at the next buffer.
    pub hang_up: bool,
}

pub struct FakePluto {
    pub address: SocketAddr,
    pub state: Arc<Mutex<State>>,
}

impl FakePluto {
    pub fn start(air: Air) -> Self {
        let values = [
            (RATE, "6857143"),
            (ADC_RATE, "6857143"),
            (FIR, "0"),
            ("iio:device0 INPUT voltage0 rf_bandwidth", "6500000"),
            (TUNING, "2400000000"),
            ("iio:device0 OUTPUT altvoltage0 powerdown", "0"),
            (MODE, "slow_attack"),
            (GAIN, "71.000000 dB"),
            (
                "iio:device0 INPUT voltage1 gain_control_mode",
                "slow_attack",
            ),
            ("iio:device0 INPUT voltage1 hardwaregain", "71.000000 dB"),
            (TX_OFF, "1"),
            (TX_GAIN, "-89.000000 dB"),
            ("iio:device0 OUTPUT voltage1 hardwaregain", "-89.000000 dB"),
        ];
        let state = Arc::new(Mutex::new(State {
            values: values.map(|(k, v)| (k.into(), v.into())).into(),
            written: Vec::new(),
            overflow: OVERFLOW, // nobody has read since it was started
            open: 0,
            hang_up: false,
        }));
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("address");
        let (st, air) = (state.clone(), Arc::new(air));
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                let (st, air) = (st.clone(), air.clone());
                std::thread::spawn(move || {
                    let mut c = Client {
                        out: s.try_clone().expect("clone"),
                        input: BufReader::new(s),
                        state: st,
                        air,
                        opened: None,
                    };
                    let _ = c.serve();
                    c.close();
                });
            }
        });
        Self { address, state }
    }

    pub fn host(&self) -> String {
        self.address.to_string()
    }

    pub fn value(&self, target: &str) -> String {
        self.state.lock().expect("lock").values[target].clone()
    }

    pub fn set(&self, target: &str, value: &str) {
        let mut st = self.state.lock().expect("lock");
        st.values.insert(target.into(), value.into());
    }
}

pub const OVERFLOW: u32 = 4;

struct Opened {
    mask: String,
    /// Silence until it is made.
    iq: Arc<OnceLock<Vec<u8>>>,
    at: usize,
    rate: f64,
    since: Instant,
    sent: usize,
    buffer: usize,
}

struct Client {
    input: BufReader<TcpStream>,
    out: TcpStream,
    state: Arc<Mutex<State>>,
    air: Arc<Air>,
    opened: Option<Opened>,
}

impl Client {
    fn answer(&mut self, n: i64) -> std::io::Result<()> {
        writeln!(self.out, "{n}")
    }

    fn close(&mut self) -> bool {
        let was = self.opened.take().is_some();
        if was {
            self.state.lock().expect("lock").open -= 1;
        }
        was
    }

    fn serve(&mut self) -> std::io::Result<()> {
        loop {
            let mut l = String::new();
            if self.input.read_line(&mut l)? == 0 {
                return Ok(());
            }
            assert!(l.ends_with("\r\n"), "{l:?}");
            let l = l.trim();
            let (command, rest) = l.split_once(' ').unwrap_or((l, ""));
            match command {
                "VERSION" => self.out.write_all(b"0.26.v0.26  \n")?,
                "PRINT" => {
                    let xml = include_str!("pluto.xml").trim_end();
                    write!(self.out, "{}\n{xml}\n", xml.len())?;
                }
                "TIMEOUT" | "SET" => self.answer(0)?,
                "READ" => self.read(rest)?,
                "WRITE" => {
                    let (target, n) = rest.rsplit_once(' ').expect("length");
                    let mut b = vec![0; n.parse().expect("length")];
                    self.input.read_exact(&mut b)?;
                    let v = String::from_utf8_lossy(&b)
                        .trim_end_matches('\0')
                        .to_owned();
                    let n = self
                        .write(target, &v)
                        .map_or_else(|e| -e, |()| b.len() as i64);
                    self.answer(n)?;
                }
                "OPEN" => {
                    let n = self.open(rest);
                    self.answer(n)?;
                }
                "CLOSE" => {
                    let n = if self.close() { 0 } else { -9 };
                    self.answer(n)?;
                }
                "READBUF" => self.samples(rest)?,
                _ => self.answer(-22)?,
            }
        }
    }

    fn read(&mut self, target: &str) -> std::io::Result<()> {
        let st = self.state.lock().expect("lock");
        let v = if target == REGISTER {
            Some(format!("0x{:x}", st.overflow))
        } else {
            st.values.get(target).cloned()
        };
        drop(st);
        match v {
            // with its terminating zero
            Some(v) => write!(self.out, "{}\n{v}\0\n", v.len() + 1),
            None => self.answer(-2),
        }
    }

    fn write(&mut self, target: &str, v: &str) -> Result<(), i64> {
        let mut st = self.state.lock().expect("lock");
        if target == REGISTER {
            if let Some(bits) = v.strip_prefix("0x80000088 0x") {
                st.overflow &= !u32::from_str_radix(bits, 16).expect("bits");
            }
            return Ok(());
        }
        if !st.values.contains_key(target) {
            return Err(2);
        }
        st.written.push((target.into(), v.into()));
        let n: f64 = v.parse().unwrap_or(0.0);
        let v = match target {
            RATE if n < 2_083_333.0 => return Err(22),
            // the transceiver rounds, and the converter follows it
            RATE => {
                let v = format!("{}", n - 1.0);
                st.values.insert(ADC_RATE.into(), v.clone());
                v
            }
            ADC_RATE if v != st.values[RATE] => return Err(22),
            TUNING if !(70e6..=6e9).contains(&n) => return Err(22),
            t if t.ends_with("hardwaregain") => {
                if st.values[&t.replace("hardwaregain", "gain_control_mode")] != "manual" {
                    return Err(1);
                }
                format!("{n:.6} dB")
            }
            _ => v.into(),
        };
        st.values.insert(target.into(), v);
        Ok(())
    }

    fn open(&mut self, rest: &str) -> i64 {
        let words: Vec<&str> = rest.split(' ').collect();
        let (samples, mask, cyclic) = match words[..] {
            ["iio:device3", samples, mask] => (samples, mask, false),
            ["iio:device3", samples, mask, "CYCLIC"] => (samples, mask, true),
            _ => return -19,
        };
        assert_eq!(mask.len(), 8);
        let mut st = self.state.lock().expect("lock");
        if st.open > 0 && cyclic {
            return -16;
        }
        st.open += 1;
        let rate: f64 = st.values[RATE].parse().expect("rate");
        let tuning: f64 = st.values[TUNING].parse().expect("tuning");
        drop(st);
        // made beside, for a slow PC: a radio answers at once
        let iq = Arc::new(OnceLock::new());
        if mask == "00000003" && !cyclic {
            let (made, air) = (iq.clone(), self.air.clone());
            let maker = std::thread::spawn(move || {
                let x = air(rate, tuning);
                made.set(x.iter().flat_map(|v| v.to_le_bytes()).collect())
            });
            let since = Instant::now();
            while !maker.is_finished() && since.elapsed() < Duration::from_secs(2) {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        self.opened = Some(Opened {
            mask: mask.into(),
            iq,
            at: 0,
            rate,
            since: Instant::now(),
            sent: 0,
            buffer: samples.parse::<usize>().expect("samples") * 4,
        });
        0
    }

    /// A buffer after the other, at the radio's pace.
    fn samples(&mut self, rest: &str) -> std::io::Result<()> {
        let n: usize = rest
            .rsplit(' ')
            .next()
            .and_then(|n| n.parse().ok())
            .expect("n");
        let Some(o) = self.opened.as_mut() else {
            return self.answer(-9);
        };
        let (mut left, mut first) = (n, true);
        while left > 0 {
            if self.state.lock().expect("lock").hang_up {
                return Err(std::io::ErrorKind::ConnectionReset.into());
            }
            let part = left.min(o.buffer);
            o.sent += part;
            let due = Duration::from_secs_f64(o.sent as f64 / 4.0 / o.rate);
            std::thread::sleep(due.saturating_sub(o.since.elapsed()));
            writeln!(self.out, "{part}")?;
            if first {
                writeln!(self.out, "{}", o.mask)?;
                first = false;
            }
            let mut b = Vec::with_capacity(part);
            if let Some(iq) = o.iq.get() {
                while b.len() < part {
                    let k = (part - b.len()).min(iq.len() - o.at);
                    b.extend_from_slice(&iq[o.at..o.at + k]);
                    o.at = (o.at + k) % iq.len();
                }
            }
            b.resize(part, 0); // nothing on the other input, or not made yet
            self.out.write_all(&b)?;
            left -= part;
        }
        Ok(())
    }
}
