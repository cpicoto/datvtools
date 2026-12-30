// SPDX-License-Identifier: GPL-3.0-or-later
//! EN 300 468 Annex A text decoding, exactly as `TsStreamMonitor.DecodeDvbString` does it.

/// Decodes a DVB SI string (optional character-table selector byte + text).
///
/// Behaviour kept from the C# on purpose (`TsStreamMonitor.cs`, `DecodeDvbString`, C#:1119-1154):
/// - no selector, or any selector other than the ones below: ISO-8859-1 (Latin-1);
/// - `0x10` (ISO-8859-n via a 2-byte table id): the 3 selector bytes are skipped but the text is
///   still decoded as Latin-1 (the table id is ignored);
/// - `0x11`: UTF-16BE; `0x15`: UTF-8 (invalid sequences become U+FFFD);
/// - any other byte below 0x20 (`0x01`-`0x0B` ISO-8859-5..15, `0x12`, `0x13`, `0x14`, `0x1F`, ...):
///   one byte is skipped and the rest is decoded as Latin-1;
/// - after decoding, control characters (< U+0020) and U+0080..U+009F (DVB emphasis and CR/LF
///   codes) are dropped and the result is trimmed of whitespace.
pub fn decode_dvb_string(bytes: &[u8]) -> String {
    let Some(&first) = bytes.first() else {
        return String::new();
    };
    #[derive(Clone, Copy)]
    enum Enc {
        Latin1,
        Utf16Be,
        Utf8,
    }
    let (enc, skip) = if first < 0x20 {
        match first {
            0x10 => (Enc::Latin1, 3),
            0x11 => (Enc::Utf16Be, 1),
            0x15 => (Enc::Utf8, 1),
            _ => (Enc::Latin1, 1),
        }
    } else {
        (Enc::Latin1, 0)
    };
    let Some(text) = bytes.get(skip..).filter(|t| !t.is_empty()) else {
        return String::new();
    };

    let decoded: String = match enc {
        Enc::Latin1 => text.iter().map(|&b| char::from(b)).collect(),
        Enc::Utf8 => String::from_utf8_lossy(text).into_owned(),
        Enc::Utf16Be => {
            let units = text
                .chunks_exact(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]));
            let mut s: String = char::decode_utf16(units)
                .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect();
            if text.len() % 2 == 1 {
                // .NET's BigEndianUnicode turns a dangling odd byte into U+FFFD.
                s.push(char::REPLACEMENT_CHARACTER);
            }
            s
        }
    };

    let filtered: String = decoded
        .chars()
        .filter(|&c| c >= '\u{20}' && !('\u{80}'..='\u{9F}').contains(&c))
        .collect();
    filtered.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::decode_dvb_string as d;

    #[test]
    fn plain_latin1_and_trim() {
        assert_eq!(d(b"  WW7ATS  "), "WW7ATS");
        assert_eq!(d(&[b'A', 0xE9, b'B']), "A\u{e9}B");
        assert_eq!(d(b""), "");
    }

    #[test]
    fn selector_bytes() {
        // 0x05 (ISO-8859-9) is skipped, text treated as Latin-1.
        assert_eq!(d(b"\x05N0CALL"), "N0CALL");
        // 0x10 skips three bytes.
        assert_eq!(d(b"\x10\x00\x02N0CALL"), "N0CALL");
        assert_eq!(d(b"\x10\x00"), "");
        // UTF-8.
        assert_eq!(d("\u{15}Jos\u{e9}".as_bytes()), "Jos\u{e9}");
        // UTF-16BE.
        assert_eq!(d(&[0x11, 0x00, b'K', 0x00, b'7']), "K7");
        // a selector alone is empty
        assert_eq!(d(&[0x15]), "");
    }

    #[test]
    fn control_and_emphasis_codes_dropped() {
        assert_eq!(d(&[0x86, b'W', b'7', 0x87, 0x8A, b'X']), "W7X");
        assert_eq!(d(b"A\x01\x1fB"), "AB");
        // The first byte below 0x20 is a selector, not a control code: skipped either way.
        assert_eq!(d(b"\x0aCALL\x0a"), "CALL");
    }
}
