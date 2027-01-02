// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! Prints which DATV hardware is on which USB and serial port.
//!
//! By default it only reads the operating system's device lists: it opens no port and sends
//! nothing. `--ask` is the exception, for the ports named there.

mod hides;
mod identify;
mod map;
mod remembered;

use std::process::ExitCode;

use anyhow::Context;
use clap::Parser;
use nusb::MaybeFuture;
use serialport::SerialPortType;

use crate::map::{Serial, Usb};

#[derive(Parser, Debug)]
#[command(
    name = "datv-ports",
    version,
    about = "Prints which DATV hardware is on which USB and serial port",
    after_help = "Without --ask it only reads the system's device lists: no port is opened and \
                  nothing is sent."
)]
struct Args {
    /// Ask these serial ports whether a HiDes receiver or transmitter is there (38400 baud, a
    /// read-only query). Name only ports where a HiDes may be: another device may not expect
    /// the bytes, and on Linux and macOS opening a port can briefly raise DTR and RTS, which
    /// some interfaces use to key a radio.
    #[arg(long, value_name = "PORT", value_delimiter = ',', num_args = 1..)]
    ask: Vec<String>,
    /// Also list the USB devices this program does not know.
    #[arg(long)]
    all: bool,
    /// Print one JSON array with every device.
    #[arg(long)]
    json: bool,
}

/// Some devices send more than their text: it ends at the first control character.
fn clean(text: &str) -> String {
    let end = text.find(char::is_control).unwrap_or(text.len());
    text[..end].trim().to_owned()
}

fn usb_devices() -> anyhow::Result<Vec<Usb>> {
    const HUB: u8 = 9;
    Ok(nusb::list_devices()
        .wait()
        .context("cannot list the USB devices")?
        .filter(|d| d.class() != HUB)
        .map(|d| Usb {
            vid: d.vendor_id(),
            pid: d.product_id(),
            product: d.product_string().map(clean),
            serial: d.serial_number().map(clean),
            bus: d.bus_id().to_owned(),
            path: d.port_chain().to_vec(),
        })
        .collect())
}

fn serial_ports() -> anyhow::Result<Vec<Serial>> {
    Ok(serialport::available_ports()
        .context("cannot list the serial ports")?
        .into_iter()
        .map(|p| Serial {
            name: p.port_name,
            usb: match p.port_type {
                SerialPortType::UsbPort(u) => Some(Usb {
                    vid: u.vid,
                    pid: u.pid,
                    product: u.product,
                    serial: u.serial_number,
                    bus: u
                        .location
                        .as_ref()
                        .map(|l| l.bus_id().to_owned())
                        .unwrap_or_default(),
                    path: u
                        .location
                        .map(|l| l.port_chain().to_vec())
                        .unwrap_or_default(),
                }),
                _ => None,
            },
            asked: None,
        })
        .collect())
}

fn or_warn<T>(list: anyhow::Result<Vec<T>>) -> Vec<T> {
    list.unwrap_or_else(|e| {
        eprintln!("warning: {e:#}");
        Vec::new()
    })
}

fn run(args: &Args) -> anyhow::Result<ExitCode> {
    // one list is still worth printing without the other
    let (devices, mut ports) = match (usb_devices(), serial_ports()) {
        (Err(usb), Err(serial)) => anyhow::bail!("{usb:#}; {serial:#}"),
        (usb, serial) => (or_warn(usb), or_warn(serial)),
    };
    let mut missing = false;
    for wanted in &args.ask {
        match ports
            .iter_mut()
            .find(|p| p.name.eq_ignore_ascii_case(wanted))
        {
            Some(port) => {
                port.asked = Some(hides::ask_port(&port.name).map_err(|e| e.to_string()));
            }
            None => {
                eprintln!("there is no serial port {wanted}");
                missing = true;
            }
        }
    }
    let entries = map::join(devices, ports);
    if args.json {
        println!("{}", map::json(&entries));
    } else {
        print!("{}", map::text(&entries, args.all));
        print!(
            "{}",
            map::absent_text(&map::absent(&entries, remembered::ports()))
        );
    }
    Ok(ExitCode::from(if missing { 3 } else { 0 }))
}

fn main() -> ExitCode {
    run(&Args::parse()).unwrap_or_else(|e| {
        eprintln!("error: {e:#}");
        ExitCode::FAILURE
    })
}
