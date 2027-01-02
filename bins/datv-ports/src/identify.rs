// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! What a USB device is, from its ids and its product name. Nothing is opened.

/// The part a device plays, which decides where it is listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// DATV hardware or a bench instrument.
    Known,
    /// A USB to serial converter: the device is whatever is wired to it.
    Adapter,
    /// Not something this program knows.
    Other,
}

impl Kind {
    pub fn word(self) -> &'static str {
        match self {
            Kind::Known => "known",
            Kind::Adapter => "serial-adapter",
            Kind::Other => "other",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub name: String,
    pub kind: Kind,
    /// False when the ids are shared by different devices.
    pub sure: bool,
}

/// Ids that belong to one device or family.
const KNOWN: &[(u16, u16, &str)] = &[
    (0x1d50, 0x6089, "HackRF One or Pro"),
    (0x1d50, 0x604b, "HackRF Jawbreaker"),
    (0x1d50, 0xcc15, "rad1o (HackRF type)"),
    (
        0x1fc9,
        0x000c,
        "HackRF in firmware update mode (or another LPC43xx)",
    ),
    (0x0bda, 0x2832, "RTL-SDR"),
    (0x0bda, 0x2838, "RTL-SDR"),
    (
        0x0456,
        0xb673,
        "Pluto type SDR (ADALM-Pluto, Pluto+, PlutoSky, mini Pluto)",
    ),
    (0x0456, 0xb674, "Pluto type SDR in firmware update mode"),
    (0x2500, 0x0020, "USRP B200 or B210"),
    (0x2500, 0x0021, "USRP B200mini"),
    (0x2500, 0x0022, "USRP B205mini"),
    (0x3923, 0x7813, "USRP B200 (National Instruments)"),
    (0x3923, 0x7814, "USRP B210 (National Instruments)"),
    (
        0x048d,
        0x9503,
        "HiDes type USB DVB-T transmitter (ITE IT9503)",
    ),
    (
        0x048d,
        0x9507,
        "HiDes type USB DVB-T transmitter (ITE IT9507)",
    ),
    (0x048d, 0x9135, "USB DVB-T receiver (ITE IT9135)"),
    (0x048d, 0x9306, "USB DVB-T receiver (ITE IT930x)"),
    (0x1422, 0x5012, "Bird 5012 power sensor"),
    (0x1d50, 0x6018, "Black Magic debug probe"),
    (0x0957, 0x0718, "Keysight 82357B GPIB adapter"),
    (0x0c26, 0x0043, "Icom IC-905"),
    (0x734c, 0x5530, "TBS 5530 DVB receiver"),
];

/// USB to serial converter chips.
const ADAPTERS: &[(u16, u16, &str)] = &[
    (0x0403, 0x6001, "FTDI FT232"),
    (0x0403, 0x6010, "FTDI FT2232, two channels"),
    (0x0403, 0x6011, "FTDI FT4232, four channels"),
    (0x0403, 0x6014, "FTDI FT232H"),
    (0x0403, 0x6015, "FTDI FT-X"),
    (0x10c4, 0xea60, "Silicon Labs CP210x"),
    (0x10c4, 0xea70, "Silicon Labs CP2105, two ports"),
    (0x1a86, 0x5523, "WCH CH341"),
    (0x1a86, 0x7523, "WCH CH340"),
    (0x1a86, 0x55d3, "WCH CH343"),
    (0x1a86, 0x55d4, "WCH CH9102"),
    (0x067b, 0x2303, "Prolific PL2303"),
    (0x067b, 0x23a3, "Prolific PL2303"),
    (0x0557, 0x2008, "ATEN"),
];

/// Names that devices with shared ids report for themselves. Icom radios have an ordinary adapter
/// chip inside and put their name in its serial number.
const BY_NAME: &[(&str, &str)] = &[
    ("ic-9700", "Icom IC-9700"),
    ("ic-7300", "Icom IC-7300"),
    ("ic-705", "Icom IC-705"),
    ("tinysa", "tinySA spectrum analyzer"),
    ("nanovna", "NanoVNA antenna analyzer"),
    ("hackrf", "HackRF"),
    ("pluto", "Pluto type SDR"),
    ("usrp", "USRP"),
    ("rtl2838", "RTL-SDR"),
    ("rtl2832", "RTL-SDR"),
];

pub fn identify(vid: u16, pid: u16, product: Option<&str>, serial: Option<&str>) -> Identity {
    let of = |name: &str, kind, sure| Identity {
        name: name.to_owned(),
        kind,
        sure,
    };
    let find = |list: &[(u16, u16, &'static str)]| {
        list.iter()
            .find(|&&(v, p, _)| (v, p) == (vid, pid))
            .map(|&(_, _, name)| name)
    };
    if let Some(name) = find(KNOWN) {
        return of(name, Kind::Known, true);
    }
    let lower = format!(
        "{} {}",
        product.unwrap_or_default(),
        serial.unwrap_or_default()
    )
    .to_lowercase();
    if let Some((_, name)) = BY_NAME.iter().find(|(part, _)| lower.contains(part)) {
        return of(name, Kind::Known, true);
    }
    if let Some(chip) = find(ADAPTERS) {
        return of(&format!("USB serial adapter ({chip})"), Kind::Adapter, true);
    }
    match (vid, pid) {
        (0x0483, 0x5740) => of(
            "tinySA, NanoVNA, SA6, ADF5355 generator or another STM32 device",
            Kind::Known,
            false,
        ),
        (0xf4ec | 0xf4ed, _) => of("Siglent instrument", Kind::Known, true),
        _ => of(product.unwrap_or("unknown device"), Kind::Other, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_name_the_device() {
        let id = identify(0x1d50, 0x6089, Some("HackRF Pro"), None);
        assert_eq!((id.kind, id.sure), (Kind::Known, true));
        assert!(id.name.contains("HackRF"));
        assert_eq!(identify(0x10c4, 0xea60, None, None).kind, Kind::Adapter);
    }

    #[test]
    fn shared_ids_are_told_apart_by_name_or_not_claimed() {
        let tiny = identify(0x0483, 0x5740, Some("tinySA"), None);
        assert_eq!(
            (tiny.name.as_str(), tiny.sure),
            ("tinySA spectrum analyzer", true)
        );
        assert!(!identify(0x0483, 0x5740, Some("ChibiOS/RT Virtual COM Port"), None).sure);
    }

    #[test]
    fn a_radio_that_names_itself_in_the_serial_number_is_not_just_an_adapter() {
        let id = identify(0x10c4, 0xea60, Some("CP2102N"), Some("IC-9700 01234567 A"));
        assert_eq!((id.name.as_str(), id.kind), ("Icom IC-9700", Kind::Known));
    }

    #[test]
    fn a_stranger_keeps_its_own_name() {
        let id = identify(0x046d, 0xc52b, Some("USB Receiver"), None);
        assert_eq!((id.name.as_str(), id.kind), ("USB Receiver", Kind::Other));
    }

    #[test]
    fn no_id_is_listed_twice() {
        let mut ids: Vec<_> = KNOWN
            .iter()
            .chain(ADAPTERS)
            .map(|&(v, p, _)| (v, p))
            .collect();
        let count = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), count);
    }
}
