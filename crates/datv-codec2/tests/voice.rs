// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2027 cpicoto

//! Transport streams with Codec 2 voice, and what comes out.

use datv_codec2::gen::{pmt, table, Transmission, PMT_PID, VOICE_PID};
use datv_codec2::{Unit, VoiceToMp2};
use datv_ts::{crc32_mpeg2, section_crc_valid};

const VOICE: &[u8] = include_bytes!("data/3200.bit");
const MP2_TICKS: u64 = 2160;

/// 7.68 s of voice at 3200 bit/s: 384 codec frames, 21 units, the last with 4 frames.
fn voice() -> Vec<u8> {
    VOICE.repeat(8)
}

fn transmission(frames: &[u8]) -> Transmission<'_> {
    Transmission {
        mode: 0,
        frames,
        callsign: "AD7NP",
        test_station: false,
        pts: 900_000,
    }
}

fn convert(ts: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    VoiceToMp2::new().process(ts, &mut out);
    out
}

fn pid(p: &[u8]) -> u16 {
    u16::from(p[1] & 0x1F) << 8 | u16::from(p[2])
}

/// Time stamps of the MP2 frames; checks their packets on the way.
fn sound(ts: &[u8]) -> Vec<u64> {
    let mut times = Vec::new();
    let mut counter = None;
    for p in ts.chunks(188).filter(|p| pid(p) == VOICE_PID) {
        assert_eq!(p[0], 0x47);
        if let Some(c) = counter.replace(p[3] & 15) {
            assert_eq!(p[3] & 15, (c + 1) & 15, "continuity");
        }
        if p[1] & 0x40 != 0 {
            let at = 4 + if p[3] & 0x20 != 0 {
                1 + usize::from(p[4])
            } else {
                0
            };
            let b = &p[at..];
            assert_eq!(b[..4], [0, 0, 1, 0xC0]);
            assert_eq!(b[14..16], [0xFF, 0xFD], "a Layer II frame");
            let t = |i: usize| u64::from(b[i]);
            times.push(
                (t(9) >> 1 & 7) << 30 | t(10) << 22 | (t(11) >> 1) << 15 | t(12) << 7 | t(13) >> 1,
            );
        }
    }
    times
}

fn steady(times: &[u64], from: u64) {
    for (i, t) in times.iter().enumerate() {
        assert_eq!(
            *t,
            (from + i as u64 * MP2_TICKS) & 0x1_FFFF_FFFF,
            "frame {i}"
        );
    }
}

/// 24 ms frames that hold the voice.
fn frames(codec_frames: usize) -> usize {
    (codec_frames * 20).div_ceil(24)
}

#[test]
fn other_streams_stay_as_they_are() {
    let v = voice();
    let mut ts = transmission(&v).stream(2);
    // the same PID, but something else on it
    for p in ts.chunks_mut(188).filter(|p| pid(p) == PMT_PID) {
        let other = table(PMT_PID, p[3] & 15, &pmt(false));
        p.copy_from_slice(&other);
    }
    assert!(convert(&ts) == ts);
    // nor does a broken table, or noise
    let mut broken = transmission(&v).stream(0);
    for p in broken.chunks_mut(188).filter(|p| pid(p) == PMT_PID) {
        p[20] ^= 1;
    }
    assert!(convert(&broken) == broken);
    let noise: Vec<u8> = (0..1000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect();
    assert!(convert(&noise) == noise);
}

#[test]
fn voice_becomes_mp2() {
    let v = voice();
    let ts = transmission(&v).stream(2);
    let out = convert(&ts);
    let times = sound(&out);
    assert_eq!(times.len(), frames(384));
    steady(&times, 900_000);
    // everything but the voice and its table is untouched and in order
    let rest = |ts: &[u8]| -> Vec<u8> {
        ts.chunks(188)
            .filter(|p| ![VOICE_PID, PMT_PID].contains(&pid(p)))
            .flatten()
            .copied()
            .collect()
    };
    assert!(rest(&out) == rest(&ts));
    let p = out
        .chunks(188)
        .find(|p| pid(p) == PMT_PID)
        .expect("a program map");
    let s = &p[5..8 + usize::from(p[7])];
    assert!(section_crc_valid(s));
    assert_eq!(s[12..17], [0x24, 0xE6, 0x41, 0xF0, 0]);
    assert_eq!(s[17..s.len() - 4], [0x03, 0xE6, 0x42, 0xF0, 0]);
}

#[test]
fn the_pieces_it_comes_in_do_not_matter() {
    let v = voice();
    let ts = transmission(&v).stream(1);
    let mut c = VoiceToMp2::new();
    let mut out = Vec::new();
    for p in ts.chunks(3 * 188) {
        c.process(p, &mut out);
    }
    assert!(out == convert(&ts));
}

#[test]
fn lost_voice_becomes_silence() {
    let v = voice();
    let mut ts = transmission(&v).stream(0);
    // units 5 to 7, each the fourth of its four packets
    ts.drain(5 * 752..8 * 752);
    let times = sound(&convert(&ts));
    assert_eq!(times.len(), frames(384));
    steady(&times, 900_000);
}

#[test]
fn a_packet_sent_twice_is_heard_once() {
    let v = voice();
    let ts: Vec<u8> = transmission(&v)
        .stream(0)
        .chunks(188)
        .flat_map(|p| [p, p])
        .flatten()
        .copied()
        .collect();
    assert_eq!(sound(&convert(&ts)).len(), frames(384));
}

/// Also when the last unit of the first was lost, and over the end of the 33-bit clock.
#[test]
fn a_new_transmission_has_its_own_time() {
    let v = voice();
    let first = transmission(&v).stream(0);
    let late = (1 << 33) - 100_000;
    let second = Transmission {
        pts: late,
        ..transmission(&v)
    }
    .stream(0);
    for cut in [0, 752] {
        let mut ts = first[..first.len() - cut].to_vec();
        ts.extend(&second);
        let times = sound(&convert(&ts));
        let (a, b) = times.split_at(times.len() - frames(384));
        // without the end, the rest of the last frame stays away
        assert_eq!(a.len(), if cut == 0 { frames(384) } else { 380 * 20 / 24 });
        steady(a, 900_000);
        steady(b, late);
    }
}

#[test]
fn every_mode_fits_its_units() {
    for (mode, full, data) in [
        (0, 19, &include_bytes!("data/3200.bit")[..]),
        (1, 26, include_bytes!("data/2400.bit")),
        (2, 19, include_bytes!("data/1600.bit")),
        (3, 22, include_bytes!("data/1400.bit")),
        (4, 24, include_bytes!("data/1300.bit")),
        (5, 26, include_bytes!("data/1200.bit")),
    ] {
        let data = data.repeat(4);
        let t = Transmission {
            mode,
            ..transmission(&data)
        };
        let units = t.units();
        assert_eq!(Unit::parse(&units[0].1).expect("a unit").frames, full);
        // 4 times 0.96 s
        assert_eq!(sound(&convert(&t.stream(0))).len(), 160, "mode {mode}");
    }
}

#[test]
fn a_mode_without_a_decoder_is_silent() {
    let v = voice();
    let mut ts = transmission(&v).stream(0);
    for p in ts.chunks_mut(188).filter(|p| pid(p) == VOICE_PID) {
        p[19] = 8;
    }
    assert!(sound(&convert(&ts)).is_empty());
}

/// Changes the section in a packet made by `table` and its checksum.
fn change(p: &mut [u8], f: impl FnOnce(&mut [u8])) {
    let end = 5 + 3 + usize::from(p[7]) - 4;
    f(&mut p[5..end]);
    let crc = crc32_mpeg2(&p[5..end]);
    p[end..end + 4].copy_from_slice(&crc.to_be_bytes());
}

#[test]
fn tables_behind_an_adaptation_field_count() {
    let v = voice();
    let plain = transmission(&v).stream(0);
    let mut ts = plain.clone();
    for p in ts
        .chunks_mut(188)
        .filter(|p| [0, PMT_PID].contains(&pid(p)))
    {
        // 6 bytes of it, and 2 of an earlier section
        p.copy_within(5..180, 13);
        p[3] |= 0x20;
        p[4..13].copy_from_slice(&[5, 0, 255, 255, 255, 255, 2, 0xAA, 0xBB]);
    }
    let out = convert(&ts);
    steady(&sound(&out), 900_000);
    assert_eq!(sound(&out).len(), frames(384));
    let of = |ts: &[u8]| -> Vec<u8> {
        let p = ts.chunks(188).find(|p| pid(p) == PMT_PID);
        p.expect("a program map").to_vec()
    };
    let (got, want) = (of(&out), of(&convert(&plain)));
    assert_eq!(got[4..13], of(&ts)[4..13]);
    assert_eq!(got[13..], want[5..180]);
}

#[test]
fn tables_for_later_change_nothing() {
    let v = voice();
    let plain = transmission(&v).stream(0);
    let mut later = table(PMT_PID, 0, &pmt(false));
    change(&mut later, |s| s[5] &= 0xFE);
    let mut ts = Vec::new();
    for unit in plain.chunks(752) {
        ts.extend_from_slice(&unit[..3 * 188]);
        ts.extend_from_slice(&later);
        ts.extend_from_slice(&unit[3 * 188..]);
    }
    assert_eq!(sound(&convert(&ts)).len(), frames(384));
    assert!(convert(&ts).chunks(188).any(|p| p == later));
}

/// `--auto` goes on to another signal, which has other things on the same PIDs.
#[test]
fn the_next_signal_stays_as_it_is() {
    let v = voice();
    let first = transmission(&v).stream(0);
    let mut video = vec![0x55; 3 * 188];
    for (i, p) in video.chunks_mut(188).enumerate() {
        let start = if i == 0 { 0x40 } else { 0 };
        p[..4].copy_from_slice(&[0x47, start | 6, 0x42, 0x10 | i as u8]);
    }
    video[4..8].copy_from_slice(&[0, 0, 1, 0xE0]);
    // before its tables
    let mut ts = first.clone();
    ts.extend(&video);
    assert!(convert(&ts).ends_with(&video));
    // with a program table that has the old PMT PID, whatever the PID of the voice has
    let mut pat = table(0, 0, &datv_codec2::gen::pat());
    change(&mut pat, |s| s[4] += 1);
    let mut ts = first;
    ts.extend(pat);
    let rest = video[188..].to_vec();
    ts.extend(&rest);
    assert!(convert(&ts).ends_with(&rest));
}
