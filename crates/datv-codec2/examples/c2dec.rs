// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2027 cpicoto

//! Decodes a raw Codec 2 file, as c2enc of the Codec 2 project writes it, to 16-bit samples at
//! 8 kHz: `c2dec <mode number, 0 = 3200 ... 5 = 1200> <in> <out>`.

use datv_codec2::{Decoder, Mode};

fn main() -> std::io::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let mode = a
        .get(1)
        .and_then(|n| n.parse().ok())
        .and_then(Mode::from_number);
    let (Some(mode), Some(input), Some(output)) = (mode, a.get(2), a.get(3)) else {
        eprintln!("c2dec <mode number> <in> <out>");
        std::process::exit(2);
    };
    let mut decoder = Decoder::new(mode);
    let mut pcm = Vec::new();
    // c2enc fills each frame up to whole bytes
    for f in std::fs::read(input)?.chunks_exact(mode.frame_bits().div_ceil(8)) {
        decoder.decode(f, 0, &mut pcm);
    }
    std::fs::write(
        output,
        pcm.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<_>>(),
    )
}
