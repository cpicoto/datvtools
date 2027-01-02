// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Kristijonas Adomaitis and OnAir contributors
// Rust port for datvrepeater (C) 2026 cpicoto. Based on OnAir by Kristijonas Adomaitis - https://on-air.dev

//! DVB-T (EN 300 744) parameters and OFDM geometry (`core/include/dect2/dvbt/dvbt.h`).

/// TPS transmission mode field s38 s39 (4K is annex F, DVB-H only).
pub const MODE_2K: u8 = 0;
/// 8K mode.
pub const MODE_8K: u8 = 1;
/// 4K mode (DVB-H).
pub const MODE_4K: u8 = 2;

/// Guard interval 1/32.
pub const GI_32: u8 = 0;
/// Guard interval 1/16.
pub const GI_16: u8 = 1;
/// Guard interval 1/8.
pub const GI_8: u8 = 2;
/// Guard interval 1/4.
pub const GI_4: u8 = 3;

/// QPSK.
pub const QPSK: u8 = 0;
/// 16-QAM.
pub const QAM16: u8 = 1;
/// 64-QAM.
pub const QAM64: u8 = 2;

/// Code rate 1/2.
pub const R12: u8 = 0;
/// Code rate 2/3.
pub const R23: u8 = 1;
/// Code rate 3/4.
pub const R34: u8 = 2;
/// Code rate 5/6.
pub const R56: u8 = 3;
/// Code rate 7/8.
pub const R78: u8 = 4;

/// Symbols per frame.
pub const SYMBOLS_PER_FRAME: usize = 68;

/// The transmission parameters a TPS block carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Params {
    /// `MODE_2K`, `MODE_8K` or `MODE_4K`.
    pub mode: u8,
    /// `GI_32` .. `GI_4`.
    pub guard: u8,
    /// `QPSK`, `QAM16`, `QAM64`.
    pub modulation: u8,
    /// 0 non-hierarchical, 1/2/3 = alpha 1/2/4.
    pub hier: u8,
    /// High-priority code rate.
    pub cr_hp: u8,
    /// Low-priority code rate.
    pub cr_lp: u8,
    /// Cell id (16 bits, over two frames).
    pub cell_id: u16,
    /// TPS length indicator 0x1F (cell id present) instead of 0x17.
    pub cell_id_length: bool,
    /// DVB-H in-depth inner interleaver (2K and 4K only).
    pub indepth: bool,
    /// The TPS carries the DVB-H signalling (length indicator 0x21).
    pub dvbh: bool,
    /// DVB-H time slicing bit.
    pub time_slicing: bool,
    /// DVB-H MPE-FEC bit.
    pub mpe_fec: bool,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            mode: MODE_2K,
            guard: GI_32,
            modulation: QAM64,
            hier: 0,
            cr_hp: R23,
            cr_lp: R23,
            cell_id: 0,
            cell_id_length: false,
            indepth: false,
            dvbh: false,
            time_slicing: false,
            mpe_fec: false,
        }
    }
}

impl Params {
    /// The C++ `operator==`: the fields that change the decoding.
    pub fn same_coding(&self, o: &Params) -> bool {
        self.mode == o.mode
            && self.guard == o.guard
            && self.modulation == o.modulation
            && self.hier == o.hier
            && self.cr_hp == o.cr_hp
            && self.cr_lp == o.cr_lp
            && self.indepth == o.indepth
    }

    /// Short text like `2K 1/4 QPSK 1/2`.
    pub fn describe(&self) -> String {
        let mode = match self.mode {
            MODE_8K => "8K",
            MODE_4K => "4K",
            _ => "2K",
        };
        let mut s = format!(
            "{mode} GI {} {} FEC {}",
            guard_name(self.guard),
            mod_name(self.modulation),
            rate_name(self.cr_hp)
        );
        if self.hier != 0 {
            s.push_str(&format!(
                " hier a={} LP {}",
                alpha_of(self.hier),
                rate_name(self.cr_lp)
            ));
        }
        s
    }
}

/// FFT size of a mode.
pub fn fft_n(mode: u8) -> usize {
    match mode {
        MODE_8K => 8192,
        MODE_4K => 4096,
        _ => 2048,
    }
}

/// Number of carriers (Kmax - Kmin + 1).
pub fn carriers_k(mode: u8) -> usize {
    match mode {
        MODE_8K => 6817,
        MODE_4K => 3409,
        _ => 1705,
    }
}

/// Data carriers per symbol.
pub fn data_carriers(mode: u8) -> usize {
    match mode {
        MODE_8K => 6048,
        MODE_4K => 3024,
        _ => 1512,
    }
}

/// Guard interval length in samples: N/32, N/16, N/8, N/4.
pub fn guard_samples(mode: u8, guard: u8) -> usize {
    fft_n(mode) >> (5 - guard.min(3))
}

/// Bits per cell.
pub fn bits_per_cell(modulation: u8) -> usize {
    2 * (modulation as usize + 1)
}

/// Hierarchy alpha.
pub fn alpha_of(hier: u8) -> u32 {
    match hier {
        2 => 2,
        3 => 4,
        _ => 1,
    }
}

/// Code rate as a fraction.
pub fn rate_value(r: u8) -> f64 {
    const R: [f64; 5] = [1.0 / 2.0, 2.0 / 3.0, 3.0 / 4.0, 5.0 / 6.0, 7.0 / 8.0];
    R[(r as usize).min(4)]
}

/// Useful (MPEG-TS) bit rate of a configuration at OFDM sample rate `fs` (Hz).
pub fn net_bitrate(p: &Params, fs: f64) -> f64 {
    let sym_sec = (fft_n(p.mode) + guard_samples(p.mode, p.guard)) as f64 / fs;
    let bits = if p.hier != 0 {
        2
    } else {
        bits_per_cell(p.modulation)
    };
    data_carriers(p.mode) as f64 * bits as f64 * rate_value(p.cr_hp) * (188.0 / 204.0) / sym_sec
}

/// The narrow DVB-T channels for amateur use (MHz, as they are named): 62.5, 125, 250, 333, 500
/// and 667 kHz, each a whole fraction of 2 MHz. Not in EN 300 744: the tezuka firmware sends
/// them, at 8/7 x the width as for every other width. "0.333" is 1/3 MHz and "0.667" 2/3 MHz
/// exactly.
pub const NARROW_MHZ: [f64; 6] = [0.0625, 0.125, 0.25, 0.333, 0.5, 0.667];

/// The narrow channel a bandwidth names, within 1 kHz: 0.3333 and 0.6667 are names too, but 0.064
/// and 0.128, which firmware up to v0.3.24-dvbt.13 sent, are not taken for their neighbours.
pub fn narrow_channel(bw_mhz: f64) -> Option<f64> {
    NARROW_MHZ
        .iter()
        .copied()
        .find(|n| (bw_mhz - n).abs() < 0.00101)
}

/// Narrower still (MHz): 5, 12.5, 25, 31.25 and 50 kHz, made in the same way. Apart from
/// [`NARROW_MHZ`] because not every receiver takes them.
pub const VERY_NARROW_MHZ: [f64; 5] = [0.005, 0.0125, 0.025, 0.03125, 0.05];

/// The very narrow channel a bandwidth names, within 0.5 kHz: 0.0313 is a name of 31.25 kHz, but
/// 0.032, which old firmware sent, is not.
pub fn very_narrow_channel(bw_mhz: f64) -> Option<f64> {
    VERY_NARROW_MHZ
        .iter()
        .copied()
        .find(|n| (bw_mhz - n).abs() < 0.000501)
}

/// The width the sample rate follows from: 1/3 and 2/3 MHz for the 333 and 667 kHz channels, the
/// narrow width for the other narrow channels, otherwise `bw_mhz` itself.
pub fn exact_bw_mhz(bw_mhz: f64) -> f64 {
    match narrow_channel(bw_mhz).or(very_narrow_channel(bw_mhz)) {
        Some(n) if (n - 0.333).abs() < 1e-9 => 1.0 / 3.0,
        Some(n) if (n - 0.667).abs() < 1e-9 => 2.0 / 3.0,
        Some(n) => n,
        None => bw_mhz,
    }
}

/// OFDM sample rate of a channel: the elementary period is 7/64 us at 8 MHz, scaled with the
/// bandwidth (8/7 x the bandwidth: 2.2857 Msps for the 2 MHz amateur DATV channels). The
/// narrow channels follow their exact width ([`exact_bw_mhz`]).
pub fn native_rate_hz(bw_mhz: f64) -> f64 {
    exact_bw_mhz(bw_mhz) * 8e6 / 7.0
}

/// "1/32" .. "1/4".
pub fn guard_name(g: u8) -> &'static str {
    ["1/32", "1/16", "1/8", "1/4"]
        .get(g as usize)
        .copied()
        .unwrap_or("?")
}

/// "QPSK", "16-QAM", "64-QAM".
pub fn mod_name(m: u8) -> &'static str {
    ["QPSK", "16-QAM", "64-QAM"]
        .get(m as usize)
        .copied()
        .unwrap_or("?")
}

/// "1/2" .. "7/8".
pub fn rate_name(r: u8) -> &'static str {
    ["1/2", "2/3", "3/4", "5/6", "7/8"]
        .get(r as usize)
        .copied()
        .unwrap_or("?")
}

/// Mode name.
pub fn mode_name(m: u8) -> &'static str {
    match m {
        MODE_2K => "2K",
        MODE_8K => "8K",
        MODE_4K => "4K",
        _ => "?",
    }
}

/// The symbol interleaver's block in symbols (in-depth: 4 for 2K, 2 for 4K).
pub fn interleaver_symbols(p: &Params) -> usize {
    if p.indepth && p.mode != MODE_8K {
        if p.mode == MODE_4K {
            2
        } else {
            4
        }
    } else {
        1
    }
}

/// Is the block starting at `sym_idx` of frame `frame_idx` an odd one?
pub fn interleaver_odd(p: &Params, frame_idx: usize, sym_idx: usize) -> bool {
    let b = interleaver_symbols(p);
    (((frame_idx & 3) * 68 + sym_idx) / b) & 1 == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_mhz_qpsk_half_rate() {
        // 2 MHz, 2K, GI 1/4, QPSK 1/2: the usual amateur setting, 1.244 Mbit/s
        let p = Params {
            mode: MODE_2K,
            guard: GI_4,
            modulation: QPSK,
            cr_hp: R12,
            ..Params::default()
        };
        let r = net_bitrate(&p, native_rate_hz(2.0));
        assert!((r - 1_244_118.0).abs() < 10.0, "{r}");
        assert_eq!(guard_samples(MODE_2K, GI_4), 512);
        assert!((native_rate_hz(8.0) - 64e6 / 7.0).abs() < 1e-6);
        // the firmware's modem rates: 48/7 MHz over 9, 12, 18, 24, 48 and 96
        for (bw, n) in [0.667, 0.5, 0.333, 0.25, 0.125, 0.0625]
            .into_iter()
            .zip([9.0, 12.0, 18.0, 24.0, 48.0, 96.0])
        {
            assert!((native_rate_hz(bw) - 48e6 / 7.0 / n).abs() < 1e-6, "{bw}");
        }
        assert_eq!(narrow_channel(0.3333), Some(0.333));
        assert_eq!(narrow_channel(2.0 / 3.0), Some(0.667));
        for old in [0.032, 0.064, 0.128, 0.256] {
            assert_eq!(narrow_channel(old), None);
            assert_eq!(very_narrow_channel(old), None);
        }
        for (bw, n) in VERY_NARROW_MHZ
            .into_iter()
            .zip([1200.0, 480.0, 240.0, 192.0, 120.0])
        {
            assert!((native_rate_hz(bw) - 48e6 / 7.0 / n).abs() < 1e-6, "{bw}");
            assert_eq!(narrow_channel(bw), None);
        }
        assert_eq!(exact_bw_mhz(0.0313), 0.03125);
        assert_eq!(very_narrow_channel(0.0625), None);
        assert_eq!(narrow_channel(1.0), None);
    }
}
