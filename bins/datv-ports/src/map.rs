// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! Joins the USB devices and the serial ports into one list, and prints it.

use serde_json::{json, Value};

use crate::hides::Answer;
use crate::identify::{identify, Identity, Kind};

#[derive(Clone, Debug, Default)]
pub struct Usb {
    pub vid: u16,
    pub pid: u16,
    pub product: Option<String>,
    pub serial: Option<String>,
    pub bus: String,
    /// Port numbers from the root hub to the device.
    pub path: Vec<u8>,
}

#[derive(Clone, Debug, Default)]
pub struct Serial {
    pub name: String,
    /// The USB device behind the port, as the serial port list describes it.
    pub usb: Option<Usb>,
    /// What answered under `--ask`, or why asking failed.
    pub asked: Option<Result<Answer, String>>,
}

/// One device, with the serial ports it provides.
#[derive(Clone, Debug)]
pub struct Entry {
    pub usb: Option<Usb>,
    pub ports: Vec<Serial>,
    pub identity: Identity,
}

/// Compares the serial numbers of a port and a device: what follows the device's number in the
/// port's, or None when they differ. Windows writes `_` for a space, and adds a channel letter to
/// the number of an FTDI chip.
fn channel(port: &Usb, device: &Usb) -> Option<String> {
    const FTDI: u16 = 0x0403;
    let plain = |s: &Option<String>| {
        let s = s.as_deref().filter(|s| !s.is_empty())?;
        Some(
            s.replace(|c: char| !c.is_ascii_alphanumeric(), "_")
                .to_uppercase(),
        )
    };
    let (port_serial, device_serial) = (plain(&port.serial)?, plain(&device.serial)?);
    let rest = port_serial.strip_prefix(&device_serial)?;
    (rest.is_empty() || (rest.len() == 1 && device.vid == FTDI)).then(|| rest.to_owned())
}

/// Which USB device a serial port belongs to. The place it is plugged in decides; the two lists
/// do not always both know it, and then the serial number or the only candidate does.
fn owner(port: &Usb, devices: &[Usb]) -> Option<usize> {
    let same: Vec<usize> = (0..devices.len())
        .filter(|&i| (devices[i].vid, devices[i].pid) == (port.vid, port.pid))
        .collect();
    let by_place = same.iter().copied().find(|&i| {
        !port.path.is_empty() && devices[i].path == port.path && devices[i].bus == port.bus
    });
    // two devices can carry the same serial number: then it decides nothing
    let by_serial = || {
        let mut fits = same
            .iter()
            .copied()
            .filter(|&i| channel(port, &devices[i]).is_some());
        fits.next().filter(|_| fits.next().is_none())
    };
    by_place.or_else(by_serial).or_else(|| {
        if let [only] = same[..] {
            Some(only)
        } else {
            None
        }
    })
}

pub fn join(devices: Vec<Usb>, ports: Vec<Serial>) -> Vec<Entry> {
    let mut entries: Vec<Entry> = devices
        .iter()
        .map(|d| Entry {
            identity: identify(d.vid, d.pid, d.product.as_deref(), d.serial.as_deref()),
            usb: Some(d.clone()),
            ports: Vec::new(),
        })
        .collect();
    for port in ports {
        match port.usb.as_ref().and_then(|u| owner(u, &devices)) {
            Some(i) => entries[i].ports.push(port),
            None => entries.push(Entry {
                identity: match &port.usb {
                    Some(u) => identify(u.vid, u.pid, u.product.as_deref(), u.serial.as_deref()),
                    None => Identity {
                        name: "serial port, not USB".into(),
                        kind: Kind::Other,
                        sure: false,
                    },
                },
                usb: port.usb.clone(),
                ports: vec![port],
            }),
        }
    }
    for entry in &mut entries {
        entry.ports.sort_by_key(|p| (p.name.len(), p.name.clone()));
    }
    let rank = |e: &Entry| match (e.identity.kind, e.ports.is_empty()) {
        (Kind::Known, _) => 0,
        (Kind::Adapter, _) => 1,
        (Kind::Other, false) => 2,
        (Kind::Other, true) => 3,
    };
    entries.sort_by_key(|e| {
        let port = e.ports.first().map(|p| (p.name.len(), p.name.clone()));
        let place = e.usb.as_ref().map(|u| (u.bus.clone(), u.path.clone()));
        (rank(e), port.is_none(), port, place)
    });
    entries
}

/// The remembered ports whose device is not connected now. The same number can appear twice, or be
/// in use by another device: Windows hands out the number of an absent device again.
pub fn absent(entries: &[Entry], remembered: Vec<Serial>) -> Vec<Serial> {
    // a remembered port without a serial number can only be compared by its ids
    let same = |now: &Option<Usb>, old: &Option<Usb>| match (now, old) {
        (Some(n), Some(o)) => {
            (n.vid, n.pid) == (o.vid, o.pid) && (o.serial.is_none() || channel(o, n).is_some())
        }
        _ => false,
    };
    let mut gone: Vec<Serial> = remembered
        .into_iter()
        .filter(|r| {
            !entries.iter().any(|e| {
                // either of the two lists may lack the serial number
                e.ports.iter().any(|p| {
                    p.name.eq_ignore_ascii_case(&r.name)
                        && (same(&p.usb, &r.usb) || same(&e.usb, &r.usb))
                })
            })
        })
        .collect();
    gone.sort_by_key(|p| (p.name.len(), p.name.clone()));
    gone
}

pub fn absent_text(gone: &[Serial]) -> String {
    if gone.is_empty() {
        return String::new();
    }
    let mut out = String::from("\nNot connected now, with the port each one had last:\n");
    let width = gone.iter().map(|p| p.name.len()).max().unwrap_or(0);
    for port in gone {
        let Some(u) = &port.usb else { continue };
        let name = identify(u.vid, u.pid, None, u.serial.as_deref()).name;
        let serial = u
            .serial
            .as_ref()
            .map(|s| format!(", serial {s}"))
            .unwrap_or_default();
        out.push_str(&format!(
            "{:<width$}  {:04x}:{:04x}  {name}{serial}\n",
            port.name, u.vid, u.pid
        ));
    }
    out
}

fn answer_text(asked: &Result<Answer, String>) -> String {
    match asked {
        Ok(Answer::Receiver { version: Some(v) }) => format!("HiDes RECEIVER, version {v}"),
        Ok(Answer::Receiver { version: None }) => "HiDes RECEIVER".into(),
        Ok(Answer::Transmitter { board }) if !board.is_empty() => {
            format!("HiDes TRANSMITTER, {board}")
        }
        Ok(Answer::Transmitter { .. }) => "HiDes TRANSMITTER".into(),
        Ok(Answer::HiDes) => "HiDes device, type unclear".into(),
        Ok(Answer::Silent) => "no HiDes answered".into(),
        Err(why) => format!("could not ask: {why}"),
    }
}

/// "2:1.4": the second USB controller, its port 1, port 4 of the hub there.
fn place(usb: &Usb, buses: &[String]) -> String {
    let bus = buses
        .iter()
        .position(|b| *b == usb.bus)
        .map_or(0, |i| i + 1);
    let path: Vec<String> = usb.path.iter().map(u8::to_string).collect();
    if path.is_empty() {
        "-".into()
    } else {
        format!("{bus}:{}", path.join("."))
    }
}

pub fn text(entries: &[Entry], all: bool) -> String {
    let mut buses: Vec<String> = entries
        .iter()
        .filter_map(|e| e.usb.as_ref())
        .map(|u| u.bus.clone())
        .collect();
    buses.sort();
    buses.dedup();

    let mut rows = vec![["SERIAL PORT", "USB SOCKET", "USB ID", "WHAT IT IS"].map(String::from)];
    let (mut hidden, mut unasked) = (0, false);
    let mut not_usb: Vec<&str> = Vec::new();
    for entry in entries {
        if let (None, [port]) = (&entry.usb, entry.ports.as_slice()) {
            if port.asked.is_none() {
                not_usb.push(&port.name);
                continue;
            }
        }
        if !all && entry.identity.kind == Kind::Other && entry.ports.is_empty() {
            hidden += 1;
            continue;
        }
        let (socket, id) = match &entry.usb {
            Some(u) => (place(u, &buses), format!("{:04x}:{:04x}", u.vid, u.pid)),
            None => ("-".into(), "-".into()),
        };
        let mut what = entry.identity.name.clone();
        if !entry.identity.sure && entry.identity.kind == Kind::Known {
            what.push_str(" (not certain)");
        }
        if let Some(usb) = &entry.usb {
            if let Some(product) = usb.product.as_ref().filter(|p| !what.contains(p.as_str())) {
                what.push_str(&format!(", \"{product}\""));
            }
            if let Some(serial) = usb.serial.as_ref().filter(|s| !s.is_empty()) {
                what.push_str(&format!(", serial {serial}"));
            }
        }
        if entry.ports.is_empty() {
            rows.push(["-".into(), socket, id, what]);
            continue;
        }
        for port in &entry.ports {
            let mut what = what.clone();
            if let (Some(p), Some(d)) = (&port.usb, &entry.usb) {
                if let Some(letter) = channel(p, d).filter(|l| !l.is_empty()) {
                    what.push_str(&format!(", channel {letter}"));
                }
            }
            if let Some(asked) = &port.asked {
                what = format!("{}; {what}", answer_text(asked));
            }
            unasked |= entry.identity.kind == Kind::Adapter && port.asked.is_none();
            rows.push([port.name.clone(), socket.clone(), id.clone(), what]);
        }
    }
    let mut out = String::new();
    if rows.len() == 1 && not_usb.is_empty() {
        out.push_str("No DATV hardware and no serial ports found.\n");
    } else {
        let width = |c: usize| rows.iter().map(|r| r[c].chars().count()).max().unwrap_or(0);
        let w = [width(0), width(1), width(2)];
        for [port, socket, id, what] in &rows {
            out.push_str(&format!(
                "{port:<0$}  {socket:<1$}  {id:<2$}  {what}\n",
                w[0], w[1], w[2]
            ));
        }
    }
    if !not_usb.is_empty() {
        let names = not_usb.join(", ");
        out.push_str(&format!(
            "\nSerial ports that are not USB (built in or virtual): {names}\n"
        ));
    }
    if unasked {
        out.push_str(
            "\nA serial adapter does not say what is wired to it. To check a port for a HiDes receiver or\n\
             transmitter: datv-ports --ask <PORT>. That sends the port a short question.\n",
        );
    }
    if hidden > 0 {
        out.push_str(&format!(
            "\n{hidden} other USB devices not shown (--all shows them).\n"
        ));
    }
    out
}

pub fn json(entries: &[Entry]) -> Value {
    let port = |p: &Serial| {
        let (answer, detail) = match &p.asked {
            None => (None, None),
            Some(Ok(Answer::Receiver { version })) => (Some("hides-receiver"), version.clone()),
            Some(Ok(Answer::Transmitter { board })) => {
                (Some("hides-transmitter"), Some(board.clone()))
            }
            Some(Ok(Answer::HiDes)) => (Some("hides"), None),
            Some(Ok(Answer::Silent)) => (Some("no-answer"), None),
            Some(Err(why)) => (Some("error"), Some(why.clone())),
        };
        json!({"port": p.name, "asked": answer, "detail": detail})
    };
    entries
        .iter()
        .map(|e| {
            json!({
                "name": e.identity.name,
                "kind": e.identity.kind.word(),
                "certain": e.identity.sure,
                "serial_ports": e.ports.iter().map(port).collect::<Vec<_>>(),
                "usb": e.usb.as_ref().map(|u| json!({
                    "vid": format!("{:04x}", u.vid),
                    "pid": format!("{:04x}", u.pid),
                    "product": u.product,
                    "serial": u.serial,
                    "bus": u.bus,
                    "path": u.path,
                })),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usb(vid: u16, pid: u16, serial: Option<&str>, path: &[u8]) -> Usb {
        Usb {
            vid,
            pid,
            product: None,
            serial: serial.map(String::from),
            bus: "1".into(),
            path: path.to_vec(),
        }
    }

    fn port(name: &str, usb: Option<Usb>) -> Serial {
        Serial {
            name: name.into(),
            usb,
            asked: None,
        }
    }

    fn entry_of<'a>(entries: &'a [Entry], name: &str) -> &'a Entry {
        entries
            .iter()
            .find(|e| e.ports.iter().any(|p| p.name == name))
            .expect("the port is in the list")
    }

    #[test]
    fn twin_adapters_without_serial_numbers_are_told_apart_by_their_socket() {
        let twins = vec![
            usb(0x1a86, 0x7523, None, &[1]),
            usb(0x1a86, 0x7523, None, &[2, 4]),
        ];
        let entries = join(
            twins,
            vec![port("COM7", Some(usb(0x1a86, 0x7523, Some("5"), &[2, 4])))],
        );
        let found = entry_of(&entries, "COM7")
            .usb
            .as_ref()
            .expect("a USB device");
        assert_eq!(found.path, [2, 4]);
        assert_eq!(entries.len(), 2);
    }

    #[test]
    fn a_port_without_a_socket_is_matched_by_serial_number() {
        let devices = vec![
            usb(0x0403, 0x6001, Some("AAA1"), &[1]),
            usb(0x0403, 0x6001, Some("BBB2"), &[2]),
        ];
        let entries = join(
            devices,
            vec![port("COM3", Some(usb(0x0403, 0x6001, Some("BBB2A"), &[])))],
        );
        assert_eq!(
            entry_of(&entries, "COM3").usb.as_ref().expect("usb").path,
            [2]
        );
    }

    #[test]
    fn a_serial_number_with_spaces_is_matched_as_windows_writes_it() {
        let devices = vec![
            usb(0x10c4, 0xea60, Some("IC-9700 01 A"), &[1]),
            usb(0x10c4, 0xea60, Some("IC-9700 01 B"), &[2]),
        ];
        let b = usb(0x10c4, 0xea60, Some("IC-9700_01_B"), &[]);
        let entries = join(devices, vec![port("COM8", Some(b))]);
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entry_of(&entries, "COM8").usb.as_ref().expect("usb").path,
            [2]
        );
    }

    #[test]
    fn the_channels_of_one_chip_are_told_apart() {
        let chip = usb(0x0403, 0x6011, Some("Debug"), &[1]);
        let b = port("COM16", Some(usb(0x0403, 0x6011, Some("DEBUGB"), &[])));
        let shown = text(&join(vec![chip], vec![b]), false);
        assert!(shown.contains("channel B"), "{shown}");
    }

    #[test]
    fn an_absent_device_shows_when_a_twin_took_its_port() {
        let twin = usb(0x10c4, 0xea60, Some("77"), &[1]);
        let entries = join(vec![twin.clone()], vec![port("COM3", Some(twin))]);
        let old = usb(0x10c4, 0xea60, Some("0001"), &[]);
        assert_eq!(absent(&entries, vec![port("COM3", Some(old))]).len(), 1);
    }

    #[test]
    fn a_serial_number_that_two_devices_share_decides_nothing() {
        let twin = |path| usb(0x10c4, 0xea60, Some("0001"), path);
        let entries = join(
            vec![twin(&[1]), twin(&[2])],
            vec![port("COM3", Some(twin(&[])))],
        );
        assert!(entry_of(&entries, "COM3")
            .usb
            .as_ref()
            .expect("usb")
            .path
            .is_empty());
        assert_eq!(entries.len(), 3);
    }

    #[test]
    fn a_connected_port_is_not_absent_when_only_the_port_list_has_its_serial_number() {
        let entries = join(
            vec![usb(0x10c4, 0xea60, None, &[1])],
            vec![port("COM3", Some(usb(0x10c4, 0xea60, Some("0001"), &[1])))],
        );
        let old = usb(0x10c4, 0xea60, Some("0001"), &[]);
        assert!(absent(&entries, vec![port("COM3", Some(old))]).is_empty());
    }

    #[test]
    fn a_port_that_fits_two_devices_is_not_guessed() {
        let twins = vec![
            usb(0x1a86, 0x7523, None, &[1]),
            usb(0x1a86, 0x7523, None, &[2]),
        ];
        let entries = join(
            twins,
            vec![port("COM7", Some(usb(0x1a86, 0x7523, None, &[])))],
        );
        assert_eq!(entries.len(), 3);
    }

    #[test]
    fn strangers_are_counted_but_their_serial_ports_are_shown() {
        let devices = vec![usb(0x046d, 1, None, &[1]), usb(0x1d50, 0x6089, None, &[2])];
        let entries = join(devices, vec![port("COM1", None)]);
        let shown = text(&entries, false);
        assert!(
            shown.contains("HackRF") && shown.contains("COM1"),
            "{shown}"
        );
        assert!(shown.contains("1 other USB devices not shown"), "{shown}");
        assert!(text(&entries, true).contains("046d:0001"));
    }

    #[test]
    fn a_remembered_port_is_absent_unless_its_own_device_has_it_now() {
        let here = usb(0x10c4, 0xea60, Some("7"), &[1]);
        let entries = join(vec![here.clone()], vec![port("COM7", Some(here.clone()))]);
        let old = usb(0x10c4, 0xea60, Some("0001"), &[]);
        let other = usb(0x1d50, 0x6018, None, &[]);
        let gone = absent(
            &entries,
            vec![
                port("COM7", Some(here)),
                port("COM7", Some(other)),
                port("COM3", Some(old)),
            ],
        );
        let shown = absent_text(&gone);
        assert_eq!(gone.len(), 2);
        assert!(
            shown.contains("COM3  10c4:ea60") && shown.contains("serial 0001"),
            "{shown}"
        );
    }

    #[test]
    fn com10_comes_after_com9() {
        let ports = vec![port("COM10", None), port("COM9", None)];
        let names: Vec<_> = join(vec![], ports)
            .iter()
            .map(|e| e.ports[0].name.clone())
            .collect();
        assert_eq!(names, ["COM9", "COM10"]);
    }

    #[test]
    fn an_answer_leads_the_line() {
        let mut asked = port("COM5", Some(usb(0x10c4, 0xea60, Some("1"), &[3])));
        asked.asked = Some(Ok(Answer::Receiver { version: None }));
        let entries = join(vec![usb(0x10c4, 0xea60, Some("1"), &[3])], vec![asked]);
        let shown = text(&entries, false);
        assert!(
            shown.contains("HiDes RECEIVER; USB serial adapter"),
            "{shown}"
        );
        assert!(!shown.contains("--ask"), "{shown}");
        assert_eq!(
            json(&entries)[0]["serial_ports"][0]["asked"],
            "hides-receiver"
        );
    }
}
