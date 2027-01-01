// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto (datvrepeater). Based on OnAir by Kristijonas Adomaitis - https://on-air.dev

//! What the programs on this receiver share: how they deliver the transport stream and how they
//! are stopped (docs/CLI.md).

use std::io::Write;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use crate::receiver::TsSink;

/// A second Ctrl+C this long after the first ends the program at once (the clean stop hangs).
const FORCE_EXIT_AFTER: Duration = Duration::from_secs(5);

/// Makes Ctrl+C set `stop` so the receiver shuts down like it does for `--seconds`: the radio
/// is told to stop and the antenna power (bias tee) goes off. The same for `kill` (SIGTERM),
/// a closed terminal (SIGHUP) and Ctrl+Break on Windows.
pub fn stop_on_ctrl_c(stop: Arc<AtomicBool>) -> Result<(), ctrlc::Error> {
    let mut first: Option<Instant> = None;
    ctrlc::set_handler(move || {
        stop.store(true, Ordering::Relaxed);
        if first.get_or_insert_with(Instant::now).elapsed() >= FORCE_EXIT_AFTER {
            std::process::exit(130);
        }
    })
}

/// Writes the packets to `file` and `udp`. The first failed file write goes to `failed` and ends
/// the file output. UDP errors are ignored: "connection refused" only means that nobody listens
/// on the port yet.
pub fn ts_sink<W: Write + Send + 'static>(
    mut file: Option<W>,
    udp: Option<UdpSocket>,
    failed: Arc<OnceLock<std::io::Error>>,
) -> TsSink {
    Box::new(move |pkts: &[u8]| {
        if let Some(f) = file.as_mut() {
            if let Err(e) = f.write_all(pkts).and_then(|()| f.flush()) {
                let _ = failed.set(e);
                file = None;
            }
        }
        if let Some(u) = &udp {
            for d in pkts.chunks(7 * 188) {
                let _ = u.send(d);
            }
        }
    })
}

/// Before `sink`: turns Codec 2 voice into MP2 sound (`--codec2`).
pub fn voice_to_mp2(mut sink: TsSink) -> TsSink {
    let mut voice = datv_codec2::VoiceToMp2::new();
    let mut out = Vec::new();
    Box::new(move |pkts: &[u8]| {
        out.clear();
        voice.process(pkts, &mut out);
        if !out.is_empty() {
            sink(&out);
        }
    })
}

/// A socket that sends to `addr`.
pub fn udp_output(addr: SocketAddr) -> std::io::Result<UdpSocket> {
    let any = if addr.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    };
    let s = UdpSocket::bind(any)?;
    s.connect(addr)?;
    Ok(s)
}

/// Makes the end of standard input set `stop`: the parent program closed the pipe or died.
pub fn stop_with_stdin(stop: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        let mut sink = [0u8; 256];
        let mut stdin = std::io::stdin().lock();
        // EOF (or an error) means the parent closed the pipe or died
        while matches!(std::io::Read::read(&mut stdin, &mut sink), Ok(n) if n > 0) {}
        stop.store(true, Ordering::Relaxed);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Takes `room` bytes, then fails like a full disk.
    struct FullDisk {
        room: usize,
    }

    impl Write for FullDisk {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            if b.len() > self.room {
                return Err(std::io::ErrorKind::StorageFull.into());
            }
            self.room -= b.len();
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_failed_ts_write_is_reported() {
        let failed = Arc::new(OnceLock::new());
        let mut sink = ts_sink(Some(FullDisk { room: 188 }), None, failed.clone());
        sink(&[0x47; 188]);
        assert!(failed.get().is_none());
        sink(&[0x47; 188]);
        assert_eq!(
            failed.get().map(std::io::Error::kind),
            Some(std::io::ErrorKind::StorageFull)
        );
    }

    #[test]
    fn udp_without_a_listener_is_not_a_failure() {
        let port = UdpSocket::bind("127.0.0.1:0").expect("bind");
        let addr = port.local_addr().expect("addr");
        drop(port);
        let udp = UdpSocket::bind("127.0.0.1:0").expect("bind");
        udp.connect(addr).expect("connect");
        let failed = Arc::new(OnceLock::new());
        let mut sink = ts_sink(None::<FullDisk>, Some(udp), failed.clone());
        for _ in 0..5 {
            sink(&[0x47; 188 * 14]);
        }
        assert!(failed.get().is_none());
    }
}
