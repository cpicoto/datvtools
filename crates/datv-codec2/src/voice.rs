// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2027 cpicoto

//! Puts MP2 sound in the place of Codec 2 voice in a transport stream.

use std::f64::consts::PI;

use datv_atv::{sound_packets, Mp2Encoder, MP2_FRAME};
use datv_ts::{crc32_mpeg2, section_crc_valid};
use tracing::{info, warn};

use crate::{Decoder, Mode, Unit, RATE_HZ};

const PACKET: usize = 188;
/// What the registration descriptor of the voice says (WW7ATS Codec 2 audio; not registered).
const FORMAT: &[u8; 4] = b"WC2A";
/// Output samples for each sample of the codec: 48 kHz.
const UP: usize = 48_000 / RATE_HZ;
/// Codec samples that go into one output sample.
const TAPS: usize = 36;
/// Time stamps count 90 kHz in 33 bits.
const TICKS_PER_SECOND: f64 = 90_000.0;
const CLOCK_WRAP: i64 = 1 << 33;
/// Lost voice up to this long becomes silence; after more, the sound starts anew.
const LONGEST_GAP_S: usize = 30;
/// The sound keeps its own time until it is this far from the time stamps.
const CLOCK_SLACK: i64 = 18_000;

/// Converts a transport stream as it comes. A stream without Codec 2 voice goes through
/// unchanged, byte for byte.
///
/// Only tables that fit in one packet are read, as the firmware sends them.
#[derive(Default)]
pub struct VoiceToMp2 {
    programs: Vec<Program>,
}

/// A program of the PAT, with the voice in it.
struct Program {
    /// Transport stream and program number: others are another signal's.
    id: [u8; 4],
    pmt_pid: u16,
    voices: Vec<Voice>,
}

impl VoiceToMp2 {
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes whole packets, appends what they become to `out`.
    pub fn process(&mut self, packets: &[u8], out: &mut Vec<u8>) {
        let (packets, rest) = packets.as_chunks::<PACKET>();
        for p in packets {
            self.packet(p, out);
        }
        out.extend_from_slice(rest);
    }

    fn packet(&mut self, p: &[u8; PACKET], out: &mut Vec<u8>) {
        let pid = u16::from(p[1] & 0x1F) << 8 | u16::from(p[2]);
        if p[0] != 0x47 {
            out.extend_from_slice(p);
        } else if pid == 0 {
            if let Some((_, s)) = section(p, 0) {
                self.programs_from(s);
            }
            out.extend_from_slice(p);
        } else if let Some(g) = self.programs.iter_mut().find(|g| g.pmt_pid == pid) {
            let converted = section(p, 2).and_then(|(at, s)| {
                let (new, pids) = convert_pmt(s)?;
                Some((at, s.len(), new, pids))
            });
            if let Some((at, old, s, pids)) = converted {
                g.voices.retain(|v| pids.contains(&v.pid));
                for pid in pids {
                    if !g.voices.iter().any(|v| v.pid == pid) {
                        g.voices.push(Voice::new(pid));
                    }
                }
                if !g.voices.is_empty() {
                    let mut q = [0xFF; PACKET];
                    q[..at].copy_from_slice(&p[..at]);
                    let end = at + s.len();
                    q[at..end].copy_from_slice(&s);
                    // what follows moves up, as the new table is never longer
                    let rest = &p[at + old..];
                    q[end..end + rest.len()].copy_from_slice(rest);
                    out.extend_from_slice(&q);
                    return;
                }
            }
            out.extend_from_slice(p);
        } else if let Some(v) = self
            .programs
            .iter_mut()
            .flat_map(|g| &mut g.voices)
            .find(|v| v.pid == pid)
        {
            v.packet(p, out);
        } else {
            out.extend_from_slice(p);
        }
    }

    fn programs_from(&mut self, pat: &[u8]) {
        let programs: Vec<([u8; 4], u16)> = pat[8..pat.len() - 4]
            .as_chunks::<4>()
            .0
            .iter()
            // program 0 is the network information
            .filter(|e| e[..2] != [0, 0])
            .map(|e| {
                let pmt_pid = u16::from(e[2] & 0x1F) << 8 | u16::from(e[3]);
                ([pat[3], pat[4], e[0], e[1]], pmt_pid)
            })
            .collect();
        self.programs
            .retain(|g| programs.contains(&(g.id, g.pmt_pid)));
        for (id, pmt_pid) in programs {
            if !self.programs.iter().any(|g| g.pmt_pid == pmt_pid) {
                self.programs.push(Program {
                    id,
                    pmt_pid,
                    voices: Vec::new(),
                });
            }
        }
    }
}

/// The first section that starts in the packet, and where, if it is of `table`, ends in the
/// packet and is in force. At least 12 bytes, checksum tested.
fn section(p: &[u8; PACKET], table: u8) -> Option<(usize, &[u8])> {
    // starts a section, no transport error, not scrambled, has a payload
    if p[1] & 0xC0 != 0x40 || p[3] & 0xD0 != 0x10 {
        return None;
    }
    let adaptation = if p[3] & 0x20 != 0 {
        1 + usize::from(p[4])
    } else {
        0
    };
    let pointer = 4 + adaptation;
    let at = pointer + 1 + usize::from(*p.get(pointer)?);
    let head = p.get(at..at + 6)?;
    // the last bit says that it applies now, not later
    if head[0] != table || head[5] & 1 == 0 {
        return None;
    }
    let end = at + 3 + (usize::from(head[1] & 0x0F) << 8 | usize::from(head[2]));
    let s = p.get(at..end)?;
    (s.len() >= 12 && section_crc_valid(s)).then_some((at, s))
}

/// The PMT with MP2 in the place of Codec 2, and the PIDs where it was.
fn convert_pmt(s: &[u8]) -> Option<(Vec<u8>, Vec<u16>)> {
    let length =
        |at: usize| Some(usize::from(s.get(at)? & 0x0F) << 8 | usize::from(*s.get(at + 1)?));
    let end = s.len() - 4;
    let mut at = 12 + length(10)?;
    let mut out = s.get(..at)?.to_vec();
    let mut pids = Vec::new();
    while at + 5 <= end {
        let next = at + 5 + length(at + 3)?;
        if next > end {
            return None;
        }
        let (head, descriptors) = s[at..next].split_at(5);
        if head[0] == 0x06 && is_voice(descriptors) {
            pids.push(u16::from(head[1] & 0x1F) << 8 | u16::from(head[2]));
            // MPEG-1 audio, without descriptors
            out.extend_from_slice(&[0x03, head[1], head[2], 0xF0, 0]);
        } else {
            out.extend_from_slice(&s[at..next]);
        }
        at = next;
    }
    let n = out.len() + 4 - 3;
    out[1] = out[1] & 0xF0 | (n >> 8) as u8;
    out[2] = n as u8;
    let crc = crc32_mpeg2(&out);
    out.extend_from_slice(&crc.to_be_bytes());
    Some((out, pids))
}

fn is_voice(mut descriptors: &[u8]) -> bool {
    while let [tag, n, rest @ ..] = descriptors {
        let Some((body, next)) = rest.split_at_checked(usize::from(*n)) else {
            return false;
        };
        if *tag == 0x05 && body.starts_with(FORMAT) {
            return true;
        }
        descriptors = next;
    }
    false
}

/// The voice on one PID.
struct Voice {
    pid: u16,
    /// Continuity counter of the last packet sent.
    counter: u8,
    /// The last packet received; a transmitter may send one twice.
    last: [u8; PACKET],
    /// Another kind of stream came on the PID: a new signal, whose tables are still to come.
    other: bool,
    talk: Option<Talk>,
    /// The mode that could not be decoded, so that it is said once.
    refused: Option<u8>,
    upsampler: Upsampler,
    encoder: Mp2Encoder,
}

/// One transmission, from key down to key up.
struct Talk {
    callsign: String,
    mode: Mode,
    decoder: Decoder,
    next_frame: u32,
    /// Time of the next sample that goes to the encoder, in 90 kHz ticks.
    time: i64,
}

impl Talk {
    /// How far `pts` is ahead of the next sample.
    fn off(&self, pts: i64) -> i64 {
        (pts - self.time + CLOCK_WRAP / 2).rem_euclid(CLOCK_WRAP) - CLOCK_WRAP / 2
    }
}

impl Voice {
    fn new(pid: u16) -> Self {
        Self {
            pid,
            counter: 15,
            last: [0; PACKET],
            other: false,
            talk: None,
            refused: None,
            upsampler: Upsampler::new(),
            encoder: Mp2Encoder::new(),
        }
    }

    fn packet(&mut self, p: &[u8; PACKET], out: &mut Vec<u8>) {
        if let Some(id) = pes_stream(p) {
            self.other = id != 0xBD;
        }
        if self.other {
            self.talk = None;
            out.extend_from_slice(p);
            return;
        }
        match p[3] >> 4 & 3 {
            // no payload: a clock reference. It repeats the counter of the packet before it.
            2 => {
                let mut q = *p;
                q[3] = q[3] & 0xF0 | self.counter;
                out.extend_from_slice(&q);
            }
            // a start, no transport error, nothing but payload
            1 if p[1] & 0xC0 == 0x40 && *p != self.last => {
                self.last = *p;
                if let Some((pts, unit)) = pes(&p[4..]) {
                    if let Some(u) = Unit::parse(unit) {
                        self.unit(pts, &u, unit[1], out);
                    }
                }
            }
            _ => {}
        }
    }

    fn unit(&mut self, pts: i64, u: &Unit<'_>, mode_number: u8, out: &mut Vec<u8>) {
        let Some(mode) = u.mode else {
            if self.refused.replace(mode_number) != Some(mode_number) {
                warn!("Codec 2 mode {mode_number} is not supported: no sound");
            }
            self.talk = None;
            return;
        };
        self.refused = None;
        let samples = mode.frame_samples();
        // frames lost since the last unit, if this is still the same transmission
        let lost = self.talk.as_ref().and_then(|t| {
            let lost = u.first_frame.checked_sub(t.next_frame)? as usize;
            // the time stamps have to tell of the same loss as the frame numbers
            let same = t.mode == mode
                && t.callsign == u.callsign
                && (lost == 0 || t.off(pts - ticks(lost * samples * UP)).abs() <= CLOCK_SLACK);
            (same && lost <= LONGEST_GAP_S * RATE_HZ / samples).then_some(lost)
        });
        let mut pcm = Vec::new();
        let mut talk = match (lost, self.talk.take()) {
            (Some(lost), Some(t)) => {
                if lost > 0 {
                    warn!(
                        "{} s of voice lost",
                        (lost * samples) as f64 / RATE_HZ as f64
                    );
                }
                pcm.resize(lost * samples, 0);
                t
            }
            _ => {
                let from = match u.callsign.as_str() {
                    "" => "a station without a call sign",
                    c => c,
                };
                info!(
                    "Codec 2 voice from {from}, {} bit/s",
                    mode.bits_per_second()
                );
                self.encoder.restart();
                self.upsampler = Upsampler::new();
                Talk {
                    callsign: u.callsign.clone(),
                    mode,
                    decoder: Decoder::new(mode),
                    next_frame: u.first_frame,
                    time: pts,
                }
            }
        };
        // where the time stamps are now, with what was lost before this unit
        let off = talk.off(pts - ticks(pcm.len() * UP));
        if off.abs() > CLOCK_SLACK {
            talk.time += off;
        }
        for i in 0..u.frames {
            talk.decoder.decode(u.data, i * mode.frame_bits(), &mut pcm);
        }
        talk.next_frame = u.first_frame.saturating_add(u.frames as u32);

        let mut sound = Vec::with_capacity(pcm.len() * UP + MP2_FRAME);
        self.upsampler.process(&pcm, &mut sound);
        if u.last {
            // fill the last frame, or its voice would never come out
            let n = (self.encoder.waiting() + sound.len()).next_multiple_of(MP2_FRAME);
            sound.resize(n - self.encoder.waiting(), 0.0);
        }
        let mut at = talk.time - ticks(self.encoder.waiting());
        talk.time += ticks(sound.len());
        let mut frames = Vec::new();
        self.encoder.feed(&sound, &mut frames);
        for f in frames {
            let pts = at.rem_euclid(CLOCK_WRAP) as f64 / TICKS_PER_SECOND;
            for mut p in sound_packets(self.pid, pts, &f) {
                self.counter = (self.counter + 1) & 15;
                p[3] |= self.counter;
                out.extend_from_slice(&p);
            }
            at += ticks(MP2_FRAME);
        }
        if !u.last {
            self.talk = Some(talk);
        }
    }
}

/// Ticks of a time stamp in so many output samples. Exact for whole codec and MP2 frames.
fn ticks(samples: usize) -> i64 {
    samples as i64 * 90 / 48
}

/// The stream ID of the PES packet that starts in this packet.
fn pes_stream(p: &[u8; PACKET]) -> Option<u8> {
    if p[1] & 0xC0 != 0x40 || p[3] & 0xD0 != 0x10 {
        return None;
    }
    let at = if p[3] & 0x20 != 0 {
        5 + usize::from(p[4])
    } else {
        4
    };
    match p.get(at..at + 4)? {
        [0, 0, 1, id] => Some(*id),
        _ => None,
    }
}

/// The time stamp and the data of a PES packet of private stream 1.
fn pes(b: &[u8]) -> Option<(i64, &[u8])> {
    if b.get(..4)? != [0, 0, 1, 0xBD] || b.get(7)? & 0x80 == 0 {
        return None;
    }
    let t = b.get(9..14)?;
    let pts = i64::from(t[0] >> 1 & 7) << 30
        | i64::from(t[1]) << 22
        | i64::from(t[2] >> 1) << 15
        | i64::from(t[3]) << 7
        | i64::from(t[4] >> 1);
    Some((pts, b.get(9 + usize::from(b[8])..)?))
}

/// From the rate of the codec to 48 kHz, with a low-pass at 4 kHz.
struct Upsampler {
    filters: Vec<[f32; TAPS]>,
    past: [f32; TAPS],
}

impl Upsampler {
    fn new() -> Self {
        let half = (TAPS / 2) as f64;
        let filters = (0..UP)
            .map(|k| {
                let mut h = [0.0f32; TAPS];
                for (i, h) in h.iter_mut().enumerate() {
                    // `past` has the newest sample first
                    let x = i as f64 - half + k as f64 / UP as f64;
                    let sinc = if x == 0.0 {
                        1.0
                    } else {
                        (PI * x).sin() / (PI * x)
                    };
                    *h = (sinc * (0.5 + 0.5 * (PI * x / half).cos())) as f32;
                }
                let sum: f32 = h.iter().sum();
                h.map(|v| v / sum)
            })
            .collect();
        Self {
            filters,
            past: [0.0; TAPS],
        }
    }

    /// 1.0 is full scale in `out`.
    fn process(&mut self, pcm: &[i16], out: &mut Vec<f32>) {
        for s in pcm {
            self.past.copy_within(..TAPS - 1, 1);
            self.past[0] = f32::from(*s) / 32768.0;
            for h in &self.filters {
                out.push(h.iter().zip(&self.past).map(|(h, v)| h * v).sum());
            }
        }
    }
}
