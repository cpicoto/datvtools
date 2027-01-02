// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2027 cpicoto

//! The decoder against the C library (tests/data/README.md).

use datv_codec2::{Decoder, Mode};

const MODES: [(u8, &[u8], &[u8]); 6] = [
    (
        0,
        include_bytes!("data/3200.bit"),
        include_bytes!("data/3200.raw"),
    ),
    (
        1,
        include_bytes!("data/2400.bit"),
        include_bytes!("data/2400.raw"),
    ),
    (
        2,
        include_bytes!("data/1600.bit"),
        include_bytes!("data/1600.raw"),
    ),
    (
        3,
        include_bytes!("data/1400.bit"),
        include_bytes!("data/1400.raw"),
    ),
    (
        4,
        include_bytes!("data/1300.bit"),
        include_bytes!("data/1300.raw"),
    ),
    (
        5,
        include_bytes!("data/1200.bit"),
        include_bytes!("data/1200.raw"),
    ),
];

#[test]
fn sounds_like_the_c_decoder() {
    for (number, bits, wanted) in MODES {
        let mode = Mode::from_number(number).expect("a mode");
        let mut decoder = Decoder::new(mode);
        let mut pcm = Vec::new();
        for f in bits.chunks_exact(mode.frame_bits().div_ceil(8)) {
            decoder.decode(f, 0, &mut pcm);
        }
        let wanted: Vec<i16> = wanted
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b))
            .collect();
        assert_eq!(pcm.len(), wanted.len(), "{mode:?}");
        let (mut power, mut error) = (0.0, 0.0);
        for (a, b) in pcm.iter().zip(&wanted) {
            power += f64::from(*b).powi(2);
            error += (f64::from(*a) - f64::from(*b)).powi(2);
        }
        let snr = 10.0 * (power / error.max(1.0)).log10();
        assert!(snr > 60.0, "{mode:?}: {snr:.1} dB");
    }
}

/// Whatever bits come, there is sound of the right length and no panic.
#[test]
fn takes_any_bits() {
    let mut seed = 7u32;
    for (number, ..) in MODES {
        let mode = Mode::from_number(number).expect("a mode");
        let mut decoder = Decoder::new(mode);
        let mut pcm = Vec::new();
        for _ in 0..300 {
            let f: Vec<u8> = (0..8)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 24) as u8
                })
                .collect();
            decoder.decode(&f, 0, &mut pcm);
        }
        assert_eq!(pcm.len(), 300 * mode.frame_samples());
    }
}
