// SPDX-License-Identifier: GPL-3.0-or-later
//! CRC32/MPEG-2 (port of `Crc32Mpeg` at the end of `TsStreamMonitor.cs`).

const fn build_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = (i as u32) << 24;
        let mut k = 0;
        while k < 8 {
            c = if c & 0x8000_0000 != 0 {
                (c << 1) ^ 0x04C1_1DB7
            } else {
                c << 1
            };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

static TABLE: [u32; 256] = build_table();

/// CRC32 (MPEG-2: polynomial 0x04C11DB7, initial value all ones, no reflection, no final xor).
pub fn crc32_mpeg2(data: &[u8]) -> u32 {
    data.iter().fold(0xFFFF_FFFF, |crc, &b| {
        (crc << 8) ^ TABLE[(((crc >> 24) ^ u32::from(b)) & 0xFF) as usize]
    })
}

/// A PSI section including its trailing CRC32 checks to zero. Sections shorter than 8 bytes are
/// rejected, as in the C# (`Crc32Mpeg.IsValid`).
pub fn section_crc_valid(section: &[u8]) -> bool {
    section.len() >= 8 && crc32_mpeg2(section) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_value() {
        // Standard CRC-32/MPEG-2 check value.
        assert_eq!(crc32_mpeg2(b"123456789"), 0x0376_E6E7);
    }

    #[test]
    fn section_with_crc_checks_to_zero() {
        let mut s = vec![
            0x00, 0xB0, 0x0D, 0x00, 0x01, 0xC1, 0x00, 0x00, 0x00, 0x01, 0xE1, 0x00,
        ];
        let crc = crc32_mpeg2(&s);
        s.extend_from_slice(&crc.to_be_bytes());
        assert!(section_crc_valid(&s));
        s[9] ^= 1;
        assert!(!section_crc_valid(&s));
        assert!(!section_crc_valid(&[0; 4]));
    }
}
