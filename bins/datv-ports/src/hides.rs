// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! Asks a serial port whether a HiDes receiver or transmitter is behind it.
//!
//! Both speak the same framing (`#`, length, sequence, code, data, checksum, CR; ITE's UART
//! protocol documents for the IT9070 receiver, v1.50, and the IT9500 transmitter, v2.05), and
//! code 0x04 only reads in both: the receiver answers with its serial port settings, the
//! transmitter with its much longer system information. Nothing is set and nothing is keyed.

use std::io::{ErrorKind, Read, Write};
use std::time::{Duration, Instant};

pub const BAUD: u32 = 38_400;
const READ_ONLY_QUERY: u8 = 0x04;
const RECEIVER_VERSION: u8 = 0x03;
/// The shortest answers to 0x04, whole packets.
const TRANSMITTER_ANSWER: usize = 48;
const RECEIVER_ANSWER: usize = 19;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Receiver {
        version: Option<String>,
    },
    Transmitter {
        board: String,
    },
    /// It speaks the protocol but refused the question.
    HiDes,
    /// Nothing usable came back.
    Silent,
}

fn query(code: u8) -> [u8; 7] {
    let mut packet = [b'#', 4, 1, code, 0, 0, b'\r'];
    packet[5] = checksum(&packet[1..5]);
    packet
}

fn checksum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0, |sum, b| sum.wrapping_add(*b))
}

/// The first intact packet with this code. Noise and other packets are skipped.
fn packet(bytes: &[u8], code: u8) -> Option<&[u8]> {
    (0..bytes.len()).find_map(|start| {
        let rest = &bytes[start..];
        let whole = rest.get(..usize::from(*rest.get(1)?) + 3)?;
        let n = whole.len();
        (n >= 7
            && whole[0] == b'#'
            && whole[3] == code
            && whole[n - 1] == b'\r'
            && whole[n - 2] == checksum(&whole[1..n - 2]))
        .then_some(whole)
    })
}

fn exchange(
    port: &mut (impl Read + Write + ?Sized),
    code: u8,
    wait: Duration,
) -> std::io::Result<Option<Vec<u8>>> {
    port.write_all(&query(code))?;
    port.flush()?;
    let end = Instant::now() + wait;
    let (mut seen, mut buffer) = (Vec::new(), [0u8; 256]);
    while Instant::now() < end {
        match port.read(&mut buffer) {
            Ok(n) => seen.extend_from_slice(&buffer[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
            Err(e) => return Err(e),
        }
        if let Some(found) = packet(&seen, code | 0x80) {
            return Ok(Some(found.to_vec()));
        }
    }
    Ok(None)
}

/// Asks on an open port, whose reads must time out.
pub fn ask(port: &mut (impl Read + Write + ?Sized), wait: Duration) -> std::io::Result<Answer> {
    let Some(reply) = exchange(port, READ_ONLY_QUERY, wait)? else {
        return Ok(Answer::Silent);
    };
    if reply[4] != 0 {
        return Ok(Answer::HiDes);
    }
    if reply.len() >= TRANSMITTER_ANSWER {
        let board = reply[22..30]
            .iter()
            .filter(|b| b.is_ascii_graphic() || **b == b' ')
            .map(|&b| char::from(b))
            .collect::<String>();
        return Ok(Answer::Transmitter {
            board: board.trim().to_owned(),
        });
    }
    if reply.len() < RECEIVER_ANSWER {
        return Ok(Answer::HiDes);
    }
    let version = exchange(port, RECEIVER_VERSION, wait)?
        .filter(|r| r.len() > 11 && r[4] == 0)
        .map(|r| format!("{}.{}.{}.{}.{}", r[5], r[6], r[7], r[8], r[9]));
    Ok(Answer::Receiver { version })
}

/// Opens the port, asks, and closes it again.
pub fn ask_port(name: &str) -> Result<Answer, serialport::Error> {
    let mut port = serialport::new(name, BAUD)
        .timeout(Duration::from_millis(100))
        .dtr_on_open(false)
        .open()?;
    port.write_request_to_send(false)?;
    port.clear(serialport::ClearBuffer::Input)?;
    Ok(ask(&mut *port, Duration::from_secs(2))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// Answers each query it knows; keeps what was written.
    struct Fake {
        answers: Vec<(u8, Vec<u8>)>,
        out: VecDeque<u8>,
        written: Vec<u8>,
    }

    impl Fake {
        fn new(answers: Vec<(u8, Vec<u8>)>) -> Self {
            Fake {
                answers,
                out: VecDeque::new(),
                written: Vec::new(),
            }
        }
    }

    impl Write for Fake {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.written.extend_from_slice(bytes);
            if let Some((_, answer)) = self.answers.iter().find(|(code, _)| *code == bytes[3]) {
                self.out.extend(answer);
            }
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Read for Fake {
        // a few bytes at a time, as a serial port delivers them
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            if self.out.is_empty() {
                std::thread::sleep(Duration::from_millis(1));
                return Err(ErrorKind::TimedOut.into());
            }
            let n = self.out.len().min(5).min(buffer.len());
            for (slot, byte) in buffer.iter_mut().zip(self.out.drain(..n)) {
                *slot = byte;
            }
            Ok(n)
        }
    }

    fn reply(code: u8, total: usize, set: &[(usize, u8)]) -> Vec<u8> {
        let mut p = vec![0; total];
        p[0] = b'#';
        p[1] = (total - 3) as u8;
        p[2] = 1;
        p[3] = code | 0x80;
        for &(at, value) in set {
            p[at] = value;
        }
        p[total - 2] = checksum(&p[1..total - 2]);
        p[total - 1] = b'\r';
        p
    }

    const WAIT: Duration = Duration::from_millis(50);

    fn answer(fake: &mut Fake) -> Answer {
        ask(fake, WAIT).expect("the fake port does not fail")
    }

    #[test]
    fn a_receiver_is_recognised_with_its_version() {
        let version = reply(3, 22, &[(5, 1), (6, 2), (7, 3), (8, 4), (9, 5)]);
        let mut fake = Fake::new(vec![(4, reply(4, 19, &[(6, 9)])), (3, version)]);
        let expected = Answer::Receiver {
            version: Some("1.2.3.4.5".into()),
        };
        assert_eq!(answer(&mut fake), expected);
    }

    #[test]
    fn a_transmitter_is_recognised_and_asked_nothing_else() {
        let name: Vec<_> = b"HV-TEST "
            .iter()
            .enumerate()
            .map(|(i, &b)| (22 + i, b))
            .collect();
        let mut fake = Fake::new(vec![(4, reply(4, 48, &name))]);
        assert_eq!(
            answer(&mut fake),
            Answer::Transmitter {
                board: "HV-TEST".into()
            }
        );
        assert_eq!(fake.written, [0x23, 4, 1, 4, 0, 9, 0x0d]);
    }

    #[test]
    fn noise_and_other_packets_before_the_answer_are_skipped() {
        let mut bytes = b"#\x04junk".to_vec();
        bytes.extend(reply(2, 20, &[]));
        bytes.extend(reply(4, 48, &[]));
        let mut fake = Fake::new(vec![(4, bytes)]);
        assert!(matches!(answer(&mut fake), Answer::Transmitter { .. }));
    }

    #[test]
    fn silence_an_echo_or_a_bad_checksum_is_not_a_hides() {
        assert_eq!(answer(&mut Fake::new(vec![])), Answer::Silent);
        assert_eq!(
            answer(&mut Fake::new(vec![(4, query(4).to_vec())])),
            Answer::Silent
        );
        let mut bad = reply(4, 48, &[]);
        bad[46] ^= 1;
        assert_eq!(answer(&mut Fake::new(vec![(4, bad)])), Answer::Silent);
    }
}
