// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! A client for `iiod`, the daemon that serves the radio's IIO devices over TCP. It speaks the
//! text protocol, which every version of the daemon understands: a command is a line; the answer
//! starts with a line holding a number, negative (an errno) for a failure.

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

/// The daemon's TCP port.
pub const PORT: u16 = 30431;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
/// Longer than the radio takes for any command (changing the sample rate calibrates it).
const ANSWER_TIMEOUT: Duration = Duration::from_secs(6);
/// More than any description of a radio.
const MAX_XML: u64 = 8 << 20;
const MAX_VALUE: u64 = 1 << 16;

const EBUSY: i64 = 16;

#[derive(Debug, thiserror::Error)]
pub enum PlutoError {
    /// No radio there, or it cannot be used now.
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Settings(String),
    #[error("the connection to the radio failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("the radio refused {what} (error {code})")]
    Refused { what: String, code: i64 },
}

impl PlutoError {
    pub(crate) fn is_busy(&self) -> bool {
        matches!(self, Self::Refused { code, .. } if *code == EBUSY)
    }
}

fn garbled(what: &str) -> PlutoError {
    std::io::Error::new(ErrorKind::InvalidData, format!("unexpected answer: {what}")).into()
}

/// `host`, `host:port` or `[ipv6]:port`.
fn host_port(address: &str) -> (&str, u16) {
    if let Some((host, port)) = address.rsplit_once(':') {
        let whole = !host.contains(':') || host.ends_with(']');
        if let (true, Ok(port)) = (whole, port.parse()) {
            return (host.trim_matches(['[', ']']), port);
        }
    }
    (address.trim_matches(['[', ']']), PORT)
}

/// One connection to the daemon.
pub struct Iiod {
    s: BufReader<TcpStream>,
}

impl Iiod {
    pub fn connect(address: &str) -> Result<Self, PlutoError> {
        let (host, port) = host_port(address);
        let none = |why: String| PlutoError::NotFound(format!("no Pluto at {address}: {why}"));
        let mut last = none("the name has no address".into());
        for a in (host, port)
            .to_socket_addrs()
            .map_err(|e| none(e.to_string()))?
        {
            match TcpStream::connect_timeout(&a, CONNECT_TIMEOUT) {
                Ok(s) => {
                    s.set_nodelay(true)?;
                    s.set_read_timeout(Some(ANSWER_TIMEOUT))?;
                    s.set_write_timeout(Some(ANSWER_TIMEOUT))?;
                    return Ok(Self {
                        s: BufReader::with_capacity(1 << 16, s),
                    });
                }
                Err(e) if e.kind() == ErrorKind::ConnectionRefused => {
                    last = none(format!(
                        "something answers, but not on port {port}, so its I/Q daemon (iiod) is \
                         not running. The WW7ATS DVB-T firmware keeps it off until the file \
                         /boot/dvbt/net_sdr (or /mnt/jffs2/net_sdr when it boots from flash) \
                         exists and the radio is restarted"
                    ));
                }
                Err(e) => last = none(e.to_string()),
            }
        }
        Err(last)
    }

    fn send(&mut self, command: &str) -> Result<(), PlutoError> {
        // one write, so that the command is one packet
        self.s.get_mut().write_all(command.as_bytes())?;
        Ok(())
    }

    fn line(&mut self) -> Result<String, PlutoError> {
        let mut b = Vec::new();
        (&mut self.s).take(256).read_until(b'\n', &mut b)?;
        if b.is_empty() {
            return Err(std::io::Error::from(ErrorKind::UnexpectedEof).into());
        }
        if b.last() != Some(&b'\n') {
            return Err(garbled("a line without an end"));
        }
        Ok(String::from_utf8_lossy(&b).trim().to_owned())
    }

    /// The number an answer starts with; a failure is an error that names `what`.
    fn number(&mut self, what: &str) -> Result<u64, PlutoError> {
        let l = self.line()?;
        let n: i64 = l.parse().map_err(|_| garbled(&l))?;
        u64::try_from(n).map_err(|_| PlutoError::Refused {
            what: what.to_owned(),
            code: -n,
        })
    }

    /// `n` bytes and the line end after them.
    fn text(&mut self, n: u64, most: u64) -> Result<String, PlutoError> {
        if n > most {
            return Err(garbled(&format!("{n} bytes of text")));
        }
        let mut b = vec![0; n as usize + 1];
        self.s.read_exact(&mut b)?;
        if b.pop() != Some(b'\n') {
            return Err(garbled("text longer than announced"));
        }
        Ok(String::from_utf8_lossy(&b)
            .trim_matches(['\0', '\n', ' '])
            .to_owned())
    }

    /// The daemon's description of the radio.
    pub fn context(&mut self) -> Result<Context, PlutoError> {
        self.send("PRINT\r\n")?;
        let n = self.number("to describe itself")?;
        let xml = self.text(n, MAX_XML)?;
        Context::parse(&xml)
    }

    /// Reads an attribute: `target` is the device, for a channel's `INPUT` or `OUTPUT` and its
    /// name, and the attribute.
    pub fn read(&mut self, target: &str) -> Result<String, PlutoError> {
        self.send(&format!("READ {target}\r\n"))?;
        let n = self.number(&format!("to read {target}"))?;
        self.text(n, MAX_VALUE)
    }

    pub fn write(&mut self, target: &str, value: &str) -> Result<(), PlutoError> {
        // the value goes with its terminating zero, as from libiio
        let n = value.len() + 1;
        self.send(&format!("WRITE {target} {n}\r\n{value}\0"))?;
        self.number(&format!("{target} = {value}")).map(drop)
    }

    /// Opens a device for reading buffers of `samples`, with the channels in `mask`; the kernel
    /// keeps up to `buffers` of them.
    pub(crate) fn open(
        &mut self,
        device: &str,
        samples: usize,
        mask: &str,
        buffers: u32,
    ) -> Result<(), PlutoError> {
        self.send(&format!("SET {device} BUFFERS_COUNT {buffers}\r\n"))?;
        self.number("the number of buffers")?;
        self.send(&format!("OPEN {device} {samples} {mask}\r\n"))?;
        self.number("to start its receiver").map(drop)
    }

    /// Whether another client has the device open. A second one that opens it in the ordinary way
    /// is not refused: it shares the samples. Only a cyclic buffer is for one client, so asking
    /// for one says whether there is another.
    pub(crate) fn in_use(
        &mut self,
        device: &str,
        samples: usize,
        mask: &str,
    ) -> Result<bool, PlutoError> {
        self.send(&format!("OPEN {device} {samples} {mask} CYCLIC\r\n"))?;
        match self.number("whether its receiver is free") {
            Ok(_) => self.close(device).map(|()| false),
            Err(e) if e.is_busy() => Ok(true),
            // opening it to receive says what is wrong
            Err(PlutoError::Refused { .. }) => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub(crate) fn close(&mut self, device: &str) -> Result<(), PlutoError> {
        self.send(&format!("CLOSE {device}\r\n"))?;
        self.number("to stop its receiver").map(drop)
    }

    /// Fills `buf` with samples of a device opened with `mask`.
    pub(crate) fn read_buffer(
        &mut self,
        device: &str,
        mask: &str,
        buf: &mut [u8],
    ) -> Result<(), PlutoError> {
        self.send(&format!("READBUF {device} {}\r\n", buf.len()))?;
        let mut done = 0;
        while done < buf.len() {
            let n = self.number("to send samples")? as usize;
            if n == 0 || n > buf.len() - done {
                return Err(garbled(&format!("{n} bytes of samples")));
            }
            if done == 0 {
                let got = self.line()?;
                if got != mask {
                    return Err(PlutoError::NotFound(
                        "another program is receiving with the other input of the radio".into(),
                    ));
                }
            }
            self.s.read_exact(&mut buf[done..done + n])?;
            done += n;
        }
        Ok(())
    }
}

/// What the daemon says the radio has.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Context {
    /// `hw_model`, `fw_version` and the like.
    pub attributes: Vec<(String, String)>,
    pub devices: Vec<Device>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    /// In the order of the bits of a channel mask.
    pub channels: Vec<Channel>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Channel {
    pub id: String,
    pub output: bool,
    pub attributes: Vec<String>,
    /// The place in a sample and the format, of a channel that has samples.
    pub scan: Option<(u32, String)>,
}

type Node<'a, 'i> = roxmltree::Node<'a, 'i>;

fn children<'a, 'i: 'a>(n: Node<'a, 'i>, tag: &'static str) -> impl Iterator<Item = Node<'a, 'i>> {
    n.children().filter(move |c| c.has_tag_name(tag))
}

/// An XML attribute, empty when there is none.
fn text_of(n: Node<'_, '_>, name: &str) -> String {
    n.attribute(name).unwrap_or("").to_owned()
}

impl Channel {
    fn parse(n: Node<'_, '_>) -> Self {
        Self {
            id: text_of(n, "id"),
            output: n.attribute("type") == Some("output"),
            attributes: children(n, "attribute")
                .map(|a| text_of(a, "name"))
                .collect(),
            scan: children(n, "scan-element")
                .next()
                .and_then(|s| Some((s.attribute("index")?.parse().ok()?, text_of(s, "format")))),
        }
    }
}

impl Context {
    fn parse(xml: &str) -> Result<Self, PlutoError> {
        let options = roxmltree::ParsingOptions {
            allow_dtd: true, // the daemon sends one
            ..Default::default()
        };
        let doc = roxmltree::Document::parse_with_options(xml, options)
            .map_err(|e| garbled(&e.to_string()))?;
        let root = doc.root_element();
        Ok(Self {
            attributes: children(root, "context-attribute")
                .map(|a| (text_of(a, "name"), text_of(a, "value")))
                .collect(),
            devices: children(root, "device")
                .map(|d| Device {
                    id: text_of(d, "id"),
                    name: text_of(d, "name"),
                    channels: children(d, "channel").map(Channel::parse).collect(),
                })
                .collect(),
        })
    }

    pub fn attribute(&self, name: &str) -> &str {
        let found = self.attributes.iter().find(|(n, _)| n == name);
        found.map_or("", |(_, v)| v.as_str())
    }

    pub fn device(&self, name: &str) -> Option<&Device> {
        self.devices.iter().find(|d| d.name == name)
    }
}

impl Device {
    pub fn channel(&self, id: &str, output: bool) -> Option<&Channel> {
        self.channels
            .iter()
            .find(|c| c.id == id && c.output == output)
    }

    /// Whether the input channel `id` has the attribute.
    pub fn has(&self, id: &str, attribute: &str) -> bool {
        self.channel(id, false)
            .is_some_and(|c| c.attributes.iter().any(|a| a == attribute))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(host_port("plutoplus.local"), ("plutoplus.local", PORT));
        assert_eq!(host_port("10.0.0.7:5"), ("10.0.0.7", 5));
        assert_eq!(host_port("fe80::1"), ("fe80::1", PORT));
        assert_eq!(host_port("[::1]:99"), ("::1", 99));
        assert_eq!(host_port("[::1]"), ("::1", PORT));
    }

    #[test]
    fn describes_a_radio() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<!DOCTYPE context [<!ELEMENT context (device | context-attribute)*><!ELEMENT device (channel | attribute)*>]>
<context name="network" description="Linux"><context-attribute name="hw_model" value="Pluto+" />
<device id="iio:device3" name="adc"><channel id="voltage0" type="input"><scan-element index="0" format="le:S12/16&gt;&gt;0" />
<attribute name="sampling_frequency" filename="in_voltage_sampling_frequency" /></channel>
<channel id="voltage0" type="output" /></device></context>"#;
        let c = Context::parse(xml).expect("parse");
        assert_eq!(c.attribute("hw_model"), "Pluto+");
        let d = c.device("adc").expect("device");
        assert_eq!((d.id.as_str(), d.channels.len()), ("iio:device3", 2));
        assert!(d.has("voltage0", "sampling_frequency") && !d.has("voltage0", "gain"));
        let scan = d.channels[0].scan.clone();
        assert_eq!(scan, Some((0, "le:S12/16>>0".into())));
        assert!(d.channels[1].output && d.channels[1].scan.is_none());
        assert!(Context::parse("<context").is_err());
    }
}
