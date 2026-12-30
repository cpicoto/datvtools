// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Kristijonas Adomaitis and OnAir contributors
// Rust port for datvrepeater (C) 2026 cpicoto. Based on OnAir by Kristijonas Adomaitis - https://on-air.dev

//! Carrier tables (EN 300 744 4.5) and the TPS block (4.6), from `core/src/dvbt/dvbt.cpp`.

use std::sync::OnceLock;

use crate::params::*;

const CP_2K: [u16; 45] = [
    0, 48, 54, 87, 141, 156, 192, 201, 255, 279, 282, 333, 432, 450, 483, 525, 531, 618, 636, 714,
    759, 765, 780, 804, 873, 888, 918, 939, 942, 969, 984, 1050, 1101, 1107, 1110, 1137, 1140,
    1146, 1206, 1269, 1323, 1377, 1491, 1683, 1704,
];
const CP_8K: [u16; 177] = [
    0, 48, 54, 87, 141, 156, 192, 201, 255, 279, 282, 333, 432, 450, 483, 525, 531, 618, 636, 714,
    759, 765, 780, 804, 873, 888, 918, 939, 942, 969, 984, 1050, 1101, 1107, 1110, 1137, 1140,
    1146, 1206, 1269, 1323, 1377, 1491, 1683, 1704, 1752, 1758, 1791, 1845, 1860, 1896, 1905, 1959,
    1983, 1986, 2037, 2136, 2154, 2187, 2229, 2235, 2322, 2340, 2418, 2463, 2469, 2484, 2508, 2577,
    2592, 2622, 2643, 2646, 2673, 2688, 2754, 2805, 2811, 2814, 2841, 2844, 2850, 2910, 2973, 3027,
    3081, 3195, 3387, 3408, 3456, 3462, 3495, 3549, 3564, 3600, 3609, 3663, 3687, 3690, 3741, 3840,
    3858, 3891, 3933, 3939, 4026, 4044, 4122, 4167, 4173, 4188, 4212, 4281, 4296, 4326, 4347, 4350,
    4377, 4392, 4458, 4509, 4515, 4518, 4545, 4548, 4554, 4614, 4677, 4731, 4785, 4899, 5091, 5112,
    5160, 5166, 5199, 5253, 5268, 5304, 5313, 5367, 5391, 5394, 5445, 5544, 5562, 5595, 5637, 5643,
    5730, 5748, 5826, 5871, 5877, 5892, 5916, 5985, 6000, 6030, 6051, 6054, 6081, 6096, 6162, 6213,
    6219, 6222, 6249, 6252, 6258, 6318, 6381, 6435, 6489, 6603, 6795, 6816,
];
const TPS_8K: [u16; 68] = [
    34, 50, 209, 346, 413, 569, 595, 688, 790, 901, 1073, 1219, 1262, 1286, 1469, 1594, 1687, 1738,
    1754, 1913, 2050, 2117, 2273, 2299, 2392, 2494, 2605, 2777, 2923, 2966, 2990, 3173, 3298, 3391,
    3442, 3458, 3617, 3754, 3821, 3977, 4003, 4096, 4198, 4309, 4481, 4627, 4670, 4694, 4877, 5002,
    5095, 5146, 5162, 5321, 5458, 5525, 5681, 5707, 5800, 5902, 6013, 6185, 6331, 6374, 6398, 6581,
    6706, 6799,
];

/// Continual pilot carriers of a mode (4K: the 8K ones below Kmax = 3408, table F.4).
pub fn continual_pilots(mode: u8) -> &'static [usize] {
    static T: OnceLock<[Vec<usize>; 3]> = OnceLock::new();
    let t = T.get_or_init(|| {
        [
            CP_2K.iter().map(|&k| k as usize).collect(),
            CP_8K.iter().map(|&k| k as usize).collect(),
            CP_8K[..89].iter().map(|&k| k as usize).collect(),
        ]
    });
    &t[(mode as usize).min(2)]
}

/// TPS carriers of a mode (2K: the first 17 of the 8K list, 4K: the first 34).
pub fn tps_carriers(mode: u8) -> &'static [usize] {
    static T: OnceLock<[Vec<usize>; 3]> = OnceLock::new();
    let t = T.get_or_init(|| {
        [
            TPS_8K[..17].iter().map(|&k| k as usize).collect(),
            TPS_8K.iter().map(|&k| k as usize).collect(),
            TPS_8K[..34].iter().map(|&k| k as usize).collect(),
        ]
    });
    &t[(mode as usize).min(2)]
}

/// The reference PRBS w_k, k = 0..6816 (x^11 + x^2 + 1, all ones).
pub fn prbs_w() -> &'static [u8] {
    static W: OnceLock<Vec<u8>> = OnceLock::new();
    W.get_or_init(|| {
        let mut w = vec![0u8; 6817];
        let mut reg: u32 = 0x7FF;
        for v in w.iter_mut() {
            *v = (reg & 1) as u8;
            let nb = ((reg >> 2) ^ reg) & 1;
            reg = (reg >> 1) | (nb << 10);
        }
        w
    })
}

/// Is carrier `k` a scattered pilot in symbol `sym_idx`?
pub fn is_scattered_pilot(k: usize, sym_idx: usize) -> bool {
    let off = 3 * (sym_idx % 4);
    k >= off && (k - off).is_multiple_of(12)
}

/// Role of every carrier of a symbol: 0 data, 1 scattered, 2 continual, 3 TPS.
pub fn carrier_roles(mode: u8, sym_idx: usize) -> Vec<u8> {
    let k_max = carriers_k(mode);
    let mut roles = vec![0u8; k_max];
    let mut k = 3 * (sym_idx % 4);
    while k < k_max {
        roles[k] = 1;
        k += 12;
    }
    for &k in continual_pilots(mode) {
        roles[k] = 2;
    }
    for &k in tps_carriers(mode) {
        roles[k] = 3;
    }
    roles
}

/// Pilot value (real) of carrier k: 4/3 * 2 * (1/2 - w_k).
pub fn pilot_value(k: usize) -> f32 {
    if prbs_w()[k] != 0 {
        -4.0 / 3.0
    } else {
        4.0 / 3.0
    }
}

// ---------------------------------------------------------------------------------------------- TPS

fn put_bits(s: &mut [u8; 68], first: usize, last: usize, mut v: u32) {
    for i in (first..=last).rev() {
        s[i] = (v & 1) as u8;
        v >>= 1;
    }
}

fn tps_bch(s: &mut [u8; 68]) {
    let mut reg: u32 = 0;
    let mut input = [0u8; 113];
    input[60..113].copy_from_slice(&s[1..54]);
    for &b in input.iter() {
        let fb = (b as u32 ^ reg) & 1;
        reg >>= 1;
        reg |= fb << 13;
        reg ^= (fb << 12) ^ (fb << 11) ^ (fb << 9) ^ (fb << 8) ^ (fb << 7) ^ (fb << 5) ^ (fb << 4);
    }
    for i in 0..14 {
        s[54 + i] = ((reg >> i) & 1) as u8;
    }
}

/// Bits s0..s67 of the TPS block of a frame (`frame_idx` 0..3 in the superframe).
pub fn tps_bits(p: &Params, frame_idx: usize) -> [u8; 68] {
    let mut s = [0u8; 68];
    s[0] = prbs_w()[0];
    put_bits(
        &mut s,
        1,
        16,
        if frame_idx & 1 == 1 { 0xCA11 } else { 0x35EE },
    );
    put_bits(
        &mut s,
        17,
        22,
        if p.dvbh {
            0x21
        } else if p.cell_id_length {
            0x1F
        } else {
            0x17
        },
    );
    put_bits(&mut s, 23, 24, (frame_idx & 3) as u32);
    put_bits(&mut s, 25, 26, p.modulation as u32);
    put_bits(&mut s, 27, 27, u32::from(p.indepth && p.mode != MODE_8K));
    put_bits(&mut s, 28, 29, p.hier as u32);
    put_bits(&mut s, 30, 32, p.cr_hp as u32);
    put_bits(&mut s, 33, 35, p.cr_lp as u32);
    put_bits(&mut s, 36, 37, p.guard as u32);
    put_bits(&mut s, 38, 39, p.mode as u32);
    let cell = if frame_idx & 1 == 1 {
        p.cell_id & 0xFF
    } else {
        (p.cell_id >> 8) & 0xFF
    };
    put_bits(&mut s, 40, 47, cell as u32);
    put_bits(&mut s, 48, 48, u32::from(p.dvbh && p.time_slicing));
    put_bits(&mut s, 49, 49, u32::from(p.dvbh && p.mpe_fec));
    put_bits(&mut s, 50, 53, 0);
    tps_bch(&mut s);
    s
}

/// Checks the 16-bit sync word (bits s1..s16). Returns `Some(odd)`.
pub fn tps_sync(b: &[u8]) -> Option<bool> {
    let v = b
        .iter()
        .take(16)
        .fold(0u32, |v, &x| (v << 1) | (x as u32 & 1));
    match v {
        0x35EE => Some(false),
        0xCA11 => Some(true),
        _ => None,
    }
}

/// Result of a TPS block decode.
#[derive(Debug, Clone, Copy)]
pub struct TpsDecoded {
    /// Transmission parameters.
    pub params: Params,
    /// Frame index in the superframe.
    pub frame_idx: usize,
    /// Odd sync word matched.
    pub odd: bool,
    /// This frame's half of the cell id, when the TPS carries one: the high byte in even frames
    /// (`frame_idx` 0 and 2), the low byte in odd ones. `params.cell_id` stays 0 here because
    /// one block never holds the whole id.
    pub cell_id_byte: Option<u8>,
}

/// Validates a 68-bit block (sync word, BCH) and extracts the parameters. `max_fix` is how many
/// bit errors (0..2) the BCH (67,53) code may correct.
pub fn tps_decode(bits: &[u8; 68], max_fix: usize) -> Option<TpsDecoded> {
    let mut s = [0u8; 68];
    for (d, b) in s.iter_mut().zip(bits.iter()) {
        *d = b & 1;
    }
    let valid = |s: &[u8; 68]| -> Option<bool> {
        let odd = tps_sync(&s[1..17])?;
        let mut chk = *s;
        tps_bch(&mut chk);
        (chk[54..68] == s[54..68]).then_some(odd)
    };
    let mut odd = valid(&s);
    if odd.is_none() && max_fix >= 1 {
        'outer: for i in 1..68 {
            s[i] ^= 1;
            odd = valid(&s);
            if odd.is_some() {
                break;
            }
            if max_fix >= 2 {
                for j in i + 1..68 {
                    s[j] ^= 1;
                    odd = valid(&s);
                    if odd.is_some() {
                        break 'outer;
                    }
                    s[j] ^= 1;
                }
            }
            s[i] ^= 1;
        }
    }
    let odd = odd?;
    let get = |a: usize, b: usize| s[a..=b].iter().fold(0u32, |v, &x| (v << 1) | x as u32);
    let len = get(17, 22);
    let mut p = Params {
        cell_id_length: len == 0x1F || len == 0x21,
        dvbh: len == 0x21,
        ..Params::default()
    };
    let frame_idx = get(23, 24) as usize;
    if odd != (frame_idx & 1 == 1) {
        return None;
    }
    p.modulation = get(25, 26) as u8;
    p.indepth = get(27, 27) != 0;
    p.hier = get(28, 29) as u8;
    p.cr_hp = get(30, 32) as u8;
    p.cr_lp = get(33, 35) as u8;
    p.guard = get(36, 37) as u8;
    p.mode = get(38, 39) as u8;
    p.time_slicing = p.dvbh && get(48, 48) != 0;
    p.mpe_fec = p.dvbh && get(49, 49) != 0;
    // Without hierarchy the LP code rate field may hold anything: read it as the HP rate.
    if p.hier == 0 && p.cr_lp > 4 {
        p.cr_lp = p.cr_hp;
    }
    if p.modulation > 2
        || p.hier > 3
        || p.cr_hp > 4
        || p.cr_lp > 4
        || p.mode > 2
        || (p.indepth && p.mode == MODE_8K)
    {
        return None;
    }
    Some(TpsDecoded {
        params: p,
        frame_idx,
        odd,
        cell_id_byte: p.cell_id_length.then(|| get(40, 47) as u8),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prbs_starts_with_eleven_ones() {
        let w = prbs_w();
        assert!(w[..11].iter().all(|&b| b == 1));
        // EN 300 744 fig. 8: after the 11 ones the sequence continues 1 1 1 1 1 1 1 1 1 1 1 0 0 0 ...
        assert_eq!(w[11], 0);
    }

    #[test]
    fn tps_roundtrip_with_errors() {
        let p = Params {
            mode: MODE_2K,
            guard: GI_4,
            modulation: QPSK,
            cr_hp: R12,
            cr_lp: R12,
            cell_id: 0xBEEF,
            cell_id_length: true,
            ..Params::default()
        };
        for f in 0..4 {
            let mut b = tps_bits(&p, f);
            let d = tps_decode(&b, 0).expect("clean");
            assert_eq!(d.frame_idx, f);
            assert!(d.params.same_coding(&p));
            let half = if f & 1 == 0 { 0xBE } else { 0xEF };
            assert_eq!(d.cell_id_byte, Some(half));
            b[20] ^= 1;
            b[40] ^= 1;
            assert!(tps_decode(&b, 0).is_none());
            let d = tps_decode(&b, 2).expect("two errors corrected");
            assert!(d.params.same_coding(&p));
        }
    }

    #[test]
    fn roles_count_data_carriers() {
        for mode in [MODE_2K, MODE_8K, MODE_4K] {
            for l in 0..4 {
                let n = carrier_roles(mode, l).iter().filter(|&&r| r == 0).count();
                assert_eq!(n, data_carriers(mode), "mode {mode} sym {l}");
            }
        }
    }
}
