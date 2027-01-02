// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! Serial ports of USB devices that were connected once. Windows keeps each device's port number
//! in the registry; the other systems keep no such list.

use crate::map::{Serial, Usb};

/// Ids and serial number from a registry key name and its instance:
/// `VID_10C4&PID_EA60` + `0001`, or `VID_0403+PID_6001+A10ABCDE` + `0000` for FTDI.
/// An instance that Windows made up (it contains `&`) is not a serial number.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn parse(device: &str, instance: &str) -> Option<Usb> {
    let mut parts = device.split(['&', '+']);
    let mut id = |prefix| u16::from_str_radix(parts.next()?.strip_prefix(prefix)?, 16).ok();
    let (vid, pid) = (id("VID_")?, id("PID_")?);
    let serial = if device.contains('+') {
        parts.next().map(String::from)
    } else {
        (!instance.contains('&')).then(|| instance.to_owned())
    };
    Some(Usb {
        vid,
        pid,
        serial,
        ..Usb::default()
    })
}

#[cfg(windows)]
pub fn ports() -> Vec<Serial> {
    use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ};
    use winreg::RegKey;

    let mut found = Vec::new();
    for bus in ["USB", "FTDIBUS"] {
        let path = format!("SYSTEM\\CurrentControlSet\\Enum\\{bus}");
        let Ok(root) = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(path, KEY_READ)
        else {
            continue;
        };
        for device in root.enum_keys().flatten() {
            let Ok(key) = root.open_subkey_with_flags(&device, KEY_READ) else {
                continue;
            };
            for instance in key.enum_keys().flatten() {
                let name = key
                    .open_subkey_with_flags(format!("{instance}\\Device Parameters"), KEY_READ)
                    .and_then(|k| k.get_value::<String, _>("PortName"));
                if let (Ok(name), Some(usb)) = (name, parse(&device, &instance)) {
                    found.push(Serial {
                        name,
                        usb: Some(usb),
                        asked: None,
                    });
                }
            }
        }
    }
    found
}

#[cfg(not(windows))]
pub fn ports() -> Vec<Serial> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(device: &str, instance: &str) -> (u16, u16, Option<String>) {
        let usb = parse(device, instance).expect("a USB id");
        (usb.vid, usb.pid, usb.serial)
    }

    #[test]
    fn registry_names_give_ids_and_real_serial_numbers() {
        assert_eq!(
            read("VID_10C4&PID_EA60", "0001"),
            (0x10c4, 0xea60, Some("0001".into()))
        );
        assert_eq!(
            read("VID_10C4&PID_EA60", "7&1C9D87F9&0&4"),
            (0x10c4, 0xea60, None)
        );
        assert_eq!(
            read("VID_0456&PID_B673&MI_03", "B&5289940&0&0003"),
            (0x0456, 0xb673, None)
        );
        let ftdi = (0x0403, 0x6001, Some("A10ABCDE".into()));
        assert_eq!(read("VID_0403+PID_6001+A10ABCDE", "0000"), ftdi);
        assert!(parse("ROOT_HUB30", "4&1&0&0").is_none());
    }
}
