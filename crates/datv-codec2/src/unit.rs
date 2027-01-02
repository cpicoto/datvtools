// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2027 cpicoto

//! The audio unit: 170 bytes, which fill one transport packet behind its header and the header
//! of its PES packet. Numbers are big-endian.
//!
//! | Bytes | |
//! | --- | --- |
//! | 0 | version (1) in the upper half; flags: 1 talking, 2 last unit, 4 test station |
//! | 1 | mode, in the numbers of the C library |
//! | 2 | codec frames in this unit |
//! | 3 | 0 |
//! | 4 to 7 | number of the first of them, counted from the start of the transmission |
//! | 8 to 13 | call sign in base 40, first character lowest; 0 none, A-Z, 0-9, `-`, `/`, `.` |
//! | 14 to 169 | the frames, bit after bit, then zeros |

use crate::Mode;

const CHARACTERS: &[u8; 40] = b" ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-/.";
const HEAD: usize = 14;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit<'a> {
    pub talking: bool,
    pub last: bool,
    /// With `_TEST` behind it for a test station.
    pub callsign: String,
    /// `None` for a mode that is not decoded (700C).
    pub mode: Option<Mode>,
    pub frames: usize,
    pub first_frame: u32,
    /// The codec frames, one after the other without a gap.
    pub data: &'a [u8],
}

impl<'a> Unit<'a> {
    pub const BYTES: usize = 170;

    /// `None` if it is no unit of this version, or holds more frames than fit.
    pub fn parse(b: &'a [u8]) -> Option<Self> {
        let b = b.get(..Self::BYTES)?;
        if b[0] >> 4 != 1 {
            return None;
        }
        let mode = Mode::from_number(b[1]);
        let frames = usize::from(b[2]);
        let data = &b[HEAD..];
        if mode.is_some_and(|m| frames * m.frame_bits() > data.len() * 8) {
            return None;
        }
        let mut rest = b[8..HEAD].iter().fold(0u64, |n, v| n << 8 | u64::from(*v));
        let mut callsign = String::new();
        for _ in 0..9 {
            callsign.push(char::from(CHARACTERS[(rest % 40) as usize]));
            rest /= 40;
        }
        callsign.truncate(callsign.trim_end().len());
        if b[0] & 4 != 0 {
            callsign.push_str("_TEST");
        }
        Some(Self {
            talking: b[0] & 1 != 0,
            last: b[0] & 2 != 0,
            callsign,
            mode,
            frames,
            first_frame: u32::from_be_bytes([b[4], b[5], b[6], b[7]]),
            data,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(head: [u8; HEAD]) -> Vec<u8> {
        let mut u = head.to_vec();
        u.resize(Unit::BYTES, 0);
        u
    }

    /// The example that was agreed with the firmware.
    #[test]
    fn reads_the_head() {
        let b = unit([0x15, 4, 24, 0, 0, 0, 1, 2, 0, 0, 0x02, 0x7F, 0x81, 0x21]);
        let u = Unit::parse(&b).expect("a unit");
        assert_eq!(u.callsign, "AD7NP_TEST");
        assert_eq!((u.talking, u.last), (true, false));
        assert_eq!((u.mode, u.frames), (Some(Mode::M1300), 24));
        assert_eq!((u.first_frame, u.data.len()), (258, 156));
    }

    #[test]
    fn refuses_what_it_does_not_know() {
        let b = unit([0x11, 0, 19, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(Unit::parse(&b).expect("a unit").callsign, "");
        assert!(Unit::parse(&b[..169]).is_none());
        for (at, v) in [(0, 0x21), (2, 20)] {
            let mut b = b.clone();
            b[at] = v;
            assert!(Unit::parse(&b).is_none(), "byte {at}");
        }
        // 700C is a unit, but there is no decoder for it
        let mut b = b.clone();
        b[1] = 8;
        b[2] = 44;
        assert_eq!(Unit::parse(&b).expect("a unit").mode, None);
    }
}
