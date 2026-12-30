// SPDX-License-Identifier: GPL-3.0-or-later
//! Test signals from datvtools' DVB-T generator, with noise, offset and clock error.
//! gen <guard 0-3> <mod 0-2> <rate 0-4> <snr dB> <offset, carriers> <ppm> <symbols> <iq.s16> <ts>
//! TS=file in the environment: send that transport stream, over and over.
//! OVER=2, 4 or 8 in the environment: that many times the native rate, a quarter of it high.
use datv_dvbt::{gen::*, params::*};
use std::{fs, io::Write};
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let f = |i: usize| a[i].parse::<f64>().unwrap();
    let p = Params {
        guard: f(1) as u8,
        modulation: f(2) as u8,
        cr_hp: f(3) as u8,
        cr_lp: f(3) as u8,
        ..Default::default()
    };
    let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let (s2, mut src) = (sent.clone(), test_ts_source(7, 1, "PORTAPACK"));
    let file = std::env::var("TS").map(|f| fs::read(f).unwrap()).ok();
    let mut at = 0;
    let mut g = Generator::new(
        p,
        Box::new(move |k: &mut [u8; 188]| {
            if let Some(ts) = &file {
                k.copy_from_slice(&ts[at..at + 188]);
                at = (at + 188) % (ts.len() / 188 * 188);
            } else {
                src(k);
            }
            s2.lock().unwrap().extend_from_slice(k);
        }),
    );
    let mut iq = Vec::new();
    let mut sym = Vec::new();
    for _ in 0..f(7) as usize {
        g.next_symbol(&mut sym);
        iq.extend_from_slice(&sym);
    }
    let over: f64 = std::env::var("OVER").map_or(1.0, |v| v.parse().unwrap());
    let (mut r, sigma) = (
        0x1234_5678_9abc_def1u64,
        10f64.powf(-f(4) / 20.0) / 2f64.sqrt() * over.sqrt(), // the SNR is in the channel
    );
    let mut u = move || {
        r ^= r << 13;
        r ^= r >> 7;
        r ^= r << 17;
        (r >> 11) as f64 / (1u64 << 53) as f64 + 1e-18
    };
    let mut o = Vec::new();
    let level = 24.0 * 128.0 / 128.0; // like a HackRF at a sensible gain, 8-bit samples
    let n = iq.len();
    let start = 777.0; // not on a symbol boundary
    for i in 0..n * over as usize {
        let t = start + i as f64 / over * (1.0 + f(6) * 1e-6);
        let k = t as usize;
        if k + 1 >= n {
            break;
        }
        let fr = (t - k as f64) as f32;
        let v = if f(6) == 0.0 && over == 1.0 {
            iq[k]
        } else {
            // windowed sinc: the outer carriers sit at 0.83 of Nyquist
            (-31i64..=32)
                .filter_map(|j| {
                    let x = j as f32 - fr;
                    let w = (std::f32::consts::PI * x / 66.0).cos().powi(2);
                    let s = if x.abs() < 1e-6 {
                        1.0
                    } else {
                        (std::f32::consts::PI * x).sin() / (std::f32::consts::PI * x)
                    };
                    iq.get((k as i64 + j) as usize).map(|v| *v * (s * w))
                })
                .sum()
        };
        let (s, c) = (2.0
            * std::f64::consts::PI
            * i as f64
            * (f(5) / 2048.0 / over + if over > 1.0 { 0.25 } else { 0.0 }))
        .sin_cos();
        let (gr, gi) = {
            let m = (-2.0 * u().ln()).sqrt() * sigma;
            let (s, c) = (2.0 * std::f64::consts::PI * u()).sin_cos();
            (m * c, m * s)
        };
        let re = v.re as f64 * c - v.im as f64 * s + gr;
        let im = v.re as f64 * s + v.im as f64 * c + gi;
        for x in [re, im] {
            o.extend_from_slice(&((x * level).round().clamp(-128.0, 127.0) as i16).to_le_bytes());
        }
    }
    fs::File::create(&a[8]).unwrap().write_all(&o).unwrap();
    fs::write(&a[9], &*sent.lock().unwrap()).unwrap();
}
