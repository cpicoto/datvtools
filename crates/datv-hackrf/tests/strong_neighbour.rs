// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! A strong narrow signal inside the wide channel searched must not cost more time than the
//! samples last: the receiver would lose samples.

mod common;

use std::time::Instant;

use common::{capture, dvbt, dvbt2, Part, Radio};
use datv_dvbt::DvbtReceiver;
use datv_dvbt2::{native_rate_hz, Complex32, Dvbt2Receiver};

#[test]
fn a_narrow_signal_in_a_wide_channel_is_not_taken_for_one() {
    let radio = Radio {
        rate: native_rate_hz(8.0),
        seed: 3,
        ..Radio::default()
    };
    for (bw, snr_db) in [(0.0625, 27.0), (0.333, 23.0)] {
        let narrow = dvbt2(bw, 0.5);
        let part = Part {
            channel: &narrow,
            offset_hz: -2.5e6,
            snr_db,
            at: 0.0,
        };
        let iq: Vec<Complex32> = capture(radio, &[part], 0.5)
            .chunks_exact(2)
            .map(|p| Complex32::new(f32::from(p[0]) / 128.0, f32::from(p[1]) / 128.0))
            .collect();
        let mut rx = Dvbt2Receiver::new(8.0);
        iq.chunks(65536).for_each(|x| rx.feed(x));
        let st = rx.status();
        // it looks like a P1 hundreds of times a second; to follow each takes too long
        assert_eq!((st.reacquisitions, st.l1_failures), (0, 0), "{bw}: {st:?}");
    }
}

/// Not a check, as it depends on the PC: how long the two searches take for a second of an 8 MHz
/// channel with a narrower signal in it. Together they must stay well below 1. A signal of 2 or
/// 4 MHz passes for one in the 8K or 4K mode of the wide channel.
#[test]
#[ignore = "a measurement: run with --release -- --ignored --nocapture"]
fn measure_search_load() {
    let radio = Radio {
        rate: native_rate_hz(8.0),
        seed: 3,
        ..Radio::default()
    };
    for bw in [0.0625, 0.333, 1.0, 2.0, 4.0] {
        for (name, narrow) in [("DVB-T", dvbt(bw, 1.0, "X")), ("DVB-T2", dvbt2(bw, 1.0))] {
            let part = Part {
                channel: &narrow,
                offset_hz: -2e6,
                snr_db: 25.0,
                at: 0.0,
            };
            let iq: Vec<Complex32> = capture(radio, &[part], 1.0)
                .chunks_exact(2)
                .map(|p| Complex32::new(f32::from(p[0]) / 128.0, f32::from(p[1]) / 128.0))
                .collect();
            let (mut t, mut t2) = (DvbtReceiver::new(8.0), Dvbt2Receiver::new(8.0));
            let start = Instant::now();
            iq.chunks(131_072).for_each(|x| t.feed(x));
            let first = start.elapsed().as_secs_f64();
            iq.chunks(131_072).for_each(|x| t2.feed(x));
            let second = start.elapsed().as_secs_f64() - first;
            println!("{name} {bw} MHz: DVB-T search {first:.2} s, DVB-T2 search {second:.2} s");
        }
    }
}
