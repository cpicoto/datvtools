// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! Generated FM-ATV signals through the whole receiver.

use std::time::Duration;

use datv_atv::gen::{at_rate, bars, TestSignal};
use datv_atv::video::WIDTH;
use datv_atv::{
    AtvMode, AtvReceiver, AtvSettings, AtvStatus, Demodulator, Frame, Sound, System, VideoDecoder,
};
use datv_ts::TsMonitor;

fn samples(cs8: &[u8]) -> Vec<(f32, f32)> {
    cs8.chunks_exact(2)
        .map(|p| (f32::from(p[0] as i8) / 128.0, f32::from(p[1] as i8) / 128.0))
        .collect()
}

/// The transport stream of `iq`, fed in pieces of `piece` samples.
fn receive(settings: AtvSettings, iq: &[(f32, f32)], piece: usize) -> (Vec<u8>, AtvStatus) {
    let mut r = AtvReceiver::new(settings).expect("threads");
    let mut ts = Vec::new();
    for c in iq.chunks(piece) {
        r.feed(c, &mut ts);
    }
    r.finish(&mut ts);
    (ts, r.status())
}

/// Presentation time and data of each PES packet of `pid`, and the clock references (all in s).
#[allow(clippy::type_complexity)]
fn unpack(ts: &[u8], pid: u16) -> (Vec<(f64, Vec<u8>)>, Vec<f64>) {
    let (mut pes, mut pcr): (Vec<Vec<u8>>, _) = (Vec::new(), Vec::new());
    let mut counter = None;
    for p in ts.chunks_exact(188) {
        assert_eq!(p[0], 0x47);
        if u16::from(p[1] & 0x1F) << 8 | u16::from(p[2]) != pid {
            continue;
        }
        let (adaptation, payload) = (p[3] & 0x20 != 0, p[3] & 0x10 != 0);
        let mut at = 4;
        if adaptation {
            at += 1 + usize::from(p[4]);
            if p[4] >= 7 && p[5] & 0x10 != 0 {
                let base = p[6..10].iter().fold(0u64, |v, b| v << 8 | u64::from(*b)) << 1
                    | u64::from(p[10] >> 7);
                pcr.push(base as f64 / 90e3);
            }
        }
        // the counter goes up with every packet that carries data, and only then
        let step = u8::from(payload);
        if let Some(c) = counter {
            assert_eq!(
                p[3] & 15,
                (c + step) & 15,
                "a packet of {pid:#x} is missing"
            );
        }
        counter = Some(p[3] & 15);
        if payload {
            if p[1] & 0x40 != 0 {
                pes.push(Vec::new());
            }
            if let Some(last) = pes.last_mut() {
                last.extend_from_slice(&p[at..]);
            }
        }
    }
    let pes = pes
        .into_iter()
        .map(|p| {
            assert_eq!(p[..3], [0, 0, 1]);
            let t = u64::from(p[9] >> 1 & 7) << 30
                | u64::from(p[10]) << 22
                | u64::from(p[11] >> 1) << 15
                | u64::from(p[12]) << 7
                | u64::from(p[13] >> 1);
            (t as f64 / 90e3, p[14..].to_vec())
        })
        .collect();
    (pes, pcr)
}

#[test]
fn the_stream_is_whole_and_in_time() {
    for (system, sound) in [(System::Ntsc, 6.5), (System::Pal, 6.0)] {
        let iq = samples(
            &TestSignal {
                sound: Some((sound, 50.0)),
                ..TestSignal::new(system)
            }
            .cs8(0.8),
        );
        let (ts, status) = receive(AtvSettings::default(), &iq, 131_072);
        // cut in other pieces, the same stream comes out
        assert!(receive(AtvSettings::default(), &iq, 50_021).0 == ts);

        assert!(status.locked && status.video.colour, "{status:?}");
        assert_eq!(status.video.system, Some(system));
        assert_eq!(status.sound_mhz, Some(sound));
        assert_eq!(status.packets, ts.len() as u64 / 188);

        // the program is there for a player
        let mut monitor = TsMonitor::new();
        for (k, d) in ts.chunks(1316).enumerate() {
            monitor.feed(Duration::from_millis(k as u64), d);
        }
        let s = monitor.status();
        assert!(s.locked, "{s:?}");
        assert!(format!("{s:?}").contains("FM-ATV"), "{s:?}");

        let (video, pcr) = unpack(&ts, 0x100);
        let (audio, _) = unpack(&ts, 0x101);
        assert_eq!(video.len() as u64, status.pictures);
        assert!(video.len() as f64 > 0.75 * 0.8 * system.frame_hz());
        for v in video.windows(2) {
            assert!((v[1].0 - v[0].0 - 1.0 / system.frame_hz()).abs() < 1e-4);
        }
        for a in audio.windows(2) {
            assert_eq!(a[0].1.len(), 384);
            assert!((a[1].0 - a[0].0 - 0.024).abs() < 1e-4);
        }
        for p in pcr.windows(2) {
            assert!((0.0..0.03).contains(&(p[1] - p[0])), "{p:?}");
        }
        // every picture and sound frame is there before its time
        assert!(!arrives_late(&ts), "{system:?}");
    }
}

/// Whether some PES packet ends after its presentation time.
fn arrives_late(ts: &[u8]) -> bool {
    let (mut clock, mut open) = (0.0, [f64::MAX; 2]);
    for p in ts.chunks_exact(188) {
        let pid = u16::from(p[1] & 0x1F) << 8 | u16::from(p[2]);
        let single = p[p.len() - 188..].to_vec();
        if pid == 0x100 && p[3] & 0x30 == 0x20 {
            let base = p[6..10].iter().fold(0u64, |v, b| v << 8 | u64::from(*b)) << 1;
            clock = base as f64 / 90e3;
        } else if pid == 0x100 || pid == 0x101 {
            let k = usize::from(pid & 1);
            if p[1] & 0x40 != 0 {
                open[k] = unpack(&single, pid).0[0].0;
            }
            if clock > open[k] {
                return true;
            }
        }
    }
    false
}

/// The pictures of a signal that is already demodulated (MHz per sample).
fn pictures(signal: &TestSignal, seconds: f64) -> (Vec<Frame>, VideoDecoder) {
    let iq = samples(&signal.cs8(seconds));
    let mut out = Vec::new();
    let mut v = VideoDecoder::new();
    v.set_sound(signal.sound.map(|s| s.0));
    // a plain discriminator will do here
    let mut last = (1.0, 0.0);
    let f: Vec<f32> = iq
        .iter()
        .map(|&(x, y)| {
            let a: (f32, f32) = (x * last.0 + y * last.1, y * last.0 - x * last.1);
            last = (x, y);
            a.1.atan2(a.0) / std::f32::consts::TAU * 20.0
        })
        .collect();
    for c in f.chunks(50_000) {
        v.feed(c, &mut out);
    }
    (out, v)
}

/// The mean of a plane over a patch.
fn mean(plane: &[u8], width: usize, x: std::ops::Range<usize>, y: std::ops::Range<usize>) -> f64 {
    let n = (x.len() * y.len()) as f64;
    y.flat_map(|l| plane[l * width..][x.clone()].iter())
        .map(|v| f64::from(*v))
        .sum::<f64>()
        / n
}

fn check_bars(f: &Frame, colour: bool, what: &str) {
    let h = f.system.height();
    assert_eq!(f.y.len(), WIDTH * h);
    for (k, [r, g, b]) in bars(colour).into_iter().enumerate() {
        let y = 0.299 * r + 0.587 * g + 0.114 * b;
        let want = [
            16.0 + 219.0 * y,
            128.0 + 224.0 * (b - y) / 1.772,
            128.0 + 224.0 * (r - y) / 1.402,
        ];
        let x = k * 90 + 24..k * 90 + 66;
        let half = x.start / 2..x.end / 2;
        // the top, the middle and the bottom of the picture
        for from in [2, h / 2, h - 34] {
            let c = from / 2..from / 2 + 16;
            let got = [
                mean(&f.y, WIDTH, x.clone(), from..from + 32),
                mean(&f.cb, WIDTH / 2, half.clone(), c.clone()),
                mean(&f.cr, WIDTH / 2, half.clone(), c),
            ];
            for (g, w) in got.iter().zip(want) {
                assert!(
                    (g - w).abs() < 4.0,
                    "{what}, bar {k}, line {from}: {got:.1?}, not {want:.1?}"
                );
            }
        }
    }
    // the white line is on its line and nowhere else
    let line = |l: usize| mean(&f.y, WIDTH, 660..700, l..l + 1);
    assert!(line(100) > 220.0, "{what}: {}", line(100));
    assert!(line(99) < 40.0 && line(101) < 40.0, "{what}");
}

#[test]
fn ntsc_pictures_have_their_colours_in_their_places() {
    colours_in_their_places(System::Ntsc);
}

#[test]
fn pal_pictures_have_their_colours_in_their_places() {
    colours_in_their_places(System::Pal);
}

fn colours_in_their_places(system: System) {
    let plain = TestSignal::new(system);
    for (what, signal) in [
        ("plain", plain.clone()),
        (
            "grey",
            TestSignal {
                colour: false,
                ..plain.clone()
            },
        ),
        (
            "no sound",
            TestSignal {
                sound: None,
                ..plain.clone()
            },
        ),
        (
            "small deviation",
            TestSignal {
                deviation_mhz: 1.5,
                sound: None,
                ..plain.clone()
            },
        ),
        (
            "inverted, off tune",
            TestSignal {
                deviation_mhz: -6.0,
                offset_mhz: 1.0,
                ..plain
            },
        ),
    ] {
        let what = format!("{system:?} {what}");
        let (frames, v) = pictures(&signal, 0.25);
        let st = v.status();
        assert!(frames.len() >= 3, "{what}: {} pictures", frames.len());
        assert_eq!(st.system, Some(system), "{what}");
        assert_eq!(st.colour, signal.colour, "{what}");
        assert_eq!(st.inverted, signal.deviation_mhz < 0.0, "{what}");
        let d = signal.deviation_mhz.abs();
        assert!((st.deviation_mhz / d - 1.0).abs() < 0.03, "{what}: {st:?}");
        assert!(
            (st.centre_mhz - signal.offset_mhz).abs() < 0.05,
            "{what}: {st:?}"
        );
        for f in &frames[1..] {
            check_bars(f, signal.colour, &what);
        }
    }
}

#[test]
fn a_weak_signal_still_has_a_picture_and_sound() {
    let signal = TestSignal {
        cnr_db: 9.0,
        dc: 0.1,
        sound: Some((6.5, 50.0)),
        ..TestSignal::new(System::Ntsc)
    };
    let iq = samples(&signal.cs8(0.5));
    let (_, status) = receive(AtvSettings::default(), &iq, 131_072);
    assert!(status.locked && status.video.colour, "{status:?}");
    assert_eq!(status.video.locks, 1);
    assert!(status.video.snr_db > 10.0, "{status:?}");
}

#[test]
fn no_signal_no_stream() {
    let mut rng = datv_atv::gen::Noise::new(11);
    let noise: Vec<_> = (0..6_000_000)
        .map(|_| (0.2 * rng.gauss() as f32, 0.2 * rng.gauss() as f32))
        .collect();
    let (ts, status) = receive(AtvSettings::default(), &noise, 131_072);
    assert!(ts.is_empty());
    assert!(!status.locked && status.sound_mhz.is_none(), "{status:?}");
}

/// The stream stops with the signal, and goes on with the next one, of another standard.
#[test]
fn follows_the_signal() {
    let quiet = TestSignal::new(System::Ntsc);
    let mut iq = samples(&quiet.cs8(0.3));
    let mut rng = datv_atv::gen::Noise::new(12);
    iq.extend((0..12_000_000).map(|_| (0.2 * rng.gauss() as f32, 0.2 * rng.gauss() as f32)));
    let mut r = AtvReceiver::new(AtvSettings {
        sound: Sound::Off,
        ..AtvSettings::default()
    })
    .expect("threads");
    let mut ts = Vec::new();
    r.feed(&iq, &mut ts);
    assert!(!ts.is_empty() && !r.status().locked, "{:?}", r.status());
    let before = ts.len();
    r.feed(&samples(&TestSignal::new(System::Pal).cs8(0.4)), &mut ts);
    assert!(r.status().locked && ts.len() > before);
    assert_eq!(r.status().video.system, Some(System::Pal));
    assert_eq!(r.status().sound_mhz, None);
    unpack(&ts, 0x100); // checks that no packet is missing
}

/// The settings for a radio at `rate_hz`, tuned `offset_hz` above the signal.
fn radio(mode: AtvMode, rate_hz: f64, usable_hz: f64, offset_hz: f64) -> AtvSettings {
    AtvSettings {
        mode,
        rate_hz,
        usable_hz,
        offset_hz,
        width_mhz: 12.0,
        ..AtvSettings::default()
    }
}

/// The pictures of a signal as a radio takes it in.
fn radio_pictures(s: &AtvSettings, iq: &[(f32, f32)], sound: Option<f64>) -> Vec<Frame> {
    let (mut d, mut v) = (Demodulator::new(s), VideoDecoder::new());
    v.set_sound(sound);
    let (mut x, mut out) = (Vec::new(), Vec::new());
    for c in iq.chunks(100_000) {
        x.clear();
        d.process(c, &mut x);
        v.feed(&x, &mut out);
    }
    assert!(!v.status().inverted, "{:?}", v.status());
    out
}

fn am_pictures(system: System, sound: f64) {
    let signal = TestSignal {
        sound: Some((sound, 25.0)),
        offset_mhz: 0.02,
        cnr_db: 40.0,
        ..TestSignal::new(system)
    };
    for whole in [true, false] {
        let iq = signal.am(0.25, whole);
        // as a HackRF and a Pluto are tuned for it
        for (rate, usable, offset) in [(20e6, 18e6, -1.75e6), (64e6 / 7.0, 8.4e6, 2.9e6)] {
            let s = radio(AtvMode::Am, rate, usable, offset);
            let frames = radio_pictures(&s, &at_rate(&iq, rate, offset), Some(sound));
            assert!(frames.len() >= 3, "{}", frames.len());
            for f in &frames[1..] {
                check_bars(f, true, &format!("{system:?} AM {whole} {rate}"));
            }
        }
    }
}

#[test]
fn ntsc_on_am() {
    am_pictures(System::Ntsc, 4.5);
}

#[test]
fn pal_on_am() {
    am_pictures(System::Pal, 6.0);
}

/// 2.4 Msps hold the coarse part of an AM picture, without colour and sound.
#[test]
fn am_in_a_narrow_radio() {
    let signal = TestSignal {
        sound: Some((4.5, 25.0)),
        offset_mhz: -0.01,
        ..TestSignal::new(System::Ntsc)
    };
    let x = at_rate(&signal.am(0.4, false), 2.4e6, 0.8e6);
    let s = radio(AtvMode::Am, 2.4e6, 2.3e6, 0.8e6);
    let (ts, status) = receive(s, &x, 65_536);
    assert!(status.locked && !status.video.colour, "{status:?}");
    assert_eq!(status.sound_mhz, None);
    assert!((status.video.centre_mhz + 0.01).abs() < 1e-3, "{status:?}");
    assert!(!arrives_late(&ts));
    for f in &radio_pictures(&s, &x, None)[1..] {
        for (k, [r, g, b]) in bars(true).into_iter().enumerate() {
            let want = 16.0 + 219.0 * (0.299 * r + 0.587 * g + 0.114 * b);
            let got = mean(&f.y, WIDTH, k * 90 + 35..k * 90 + 55, 200..300);
            assert!((got - want).abs() < 6.0, "bar {k}: {got:.1}, not {want:.1}");
        }
    }
}

/// The whole way at the rates of the radios that cannot do 20 Msps.
#[test]
fn both_kinds_at_the_rate_of_a_pluto() {
    let fm = TestSignal {
        deviation_mhz: 3.0,
        sound: Some((4.5, 50.0)),
        ..TestSignal::new(System::Ntsc)
    };
    let rate = 13_714_286.0;
    let s = radio(AtvMode::Fm, rate, 12e6, 0.0);
    let (ts, status) = receive(s, &at_rate(&fm.fm(0.4), rate, 0.0), 65_536);
    assert!(status.locked && status.video.colour, "{status:?}");
    assert_eq!(status.sound_mhz, Some(4.5));
    assert!(!arrives_late(&ts));

    let am = TestSignal {
        sound: Some((5.5, 50.0)),
        ..TestSignal::new(System::Pal)
    };
    let (rate, offset) = (9_142_857.0, 2.9e6);
    let s = radio(AtvMode::Am, rate, 8.4e6, offset);
    let (ts, status) = receive(s, &at_rate(&am.am(0.4, true), rate, offset), 65_536);
    assert!(status.locked && status.video.colour, "{status:?}");
    assert_eq!(status.sound_mhz, Some(5.5));
    assert!(
        (status.sound_deviation_khz - 50.0).abs() < 4.0,
        "{status:?}"
    );
    assert!(!arrives_late(&ts));
}

/// A signal near the noise gets a picture with the narrower filter, and the wide one again, with the
/// sound, when it is stronger. The picture goes on meanwhile.
#[test]
fn a_weak_signal_gets_a_narrower_filter() {
    let s = |cnr_db| TestSignal {
        cnr_db,
        deviation_mhz: 8.0,
        ..TestSignal::new(System::Ntsc)
    };
    let weak = samples(&s(4.0).cs8(1.0));
    // 30 pictures, so that the strong one goes on where the weak one ended
    let strong = samples(&s(20.0).cs8(1.7));
    let mut r = AtvReceiver::new(AtvSettings::default()).expect("threads");
    let mut ts = Vec::new();
    r.feed(&weak[..20_020_000.min(weak.len())], &mut ts);
    let st = r.status();
    assert!(st.locked && st.width_mhz == 10.0, "{st:?}");
    assert_eq!(st.sound_mhz, None);
    let locks = st.video.locks;
    r.feed(&strong, &mut ts);
    let st = r.status();
    assert!(st.locked && st.width_mhz == 17.0, "{st:?}");
    assert_eq!(st.sound_mhz, Some(6.5));
    // one more at most: where the two were joined
    assert!(st.video.locks <= locks + 1, "{st:?}");
}
