// SPDX-License-Identifier: GPL-3.0-or-later
//! Byte-stream framing and packet iteration, copied from the C# receive loops.

use datv_ts::{find_payload_start, SYNC_BYTE, TS_PACKET_SIZE};

/// Datagram size of every UDP output: 7 TS packets (C# `TsPacketSize * 7`,
/// `TsStreamMonitor.cs:122` and `:262`).
pub const UNIT_SIZE: usize = TS_PACKET_SIZE * 7;

/// Read buffer of the C# HTTP loop (`chunk * 16`, `TsStreamMonitor.cs:264`). Bytes pushed in one go
/// beyond this are handled in buffer-sized steps, as the C# reads would be.
const READ_BUFFER: usize = UNIT_SIZE * 16;

/// HTTP `/stream.ts` framing, a port of the C# `HttpReceiveLoop` inner loop
/// (`TsStreamMonitor.cs:288-310`): after each read, find the first `0x47` in the buffered bytes,
/// hand over the whole packets from there in units of up to 1316 bytes, keep the tail.
///
/// Each unit is what the C# forwards as one UDP datagram and feeds to `ProcessDatagram`.
#[derive(Debug, Default)]
pub struct StreamFramer {
    buf: Vec<u8>,
}

impl StreamFramer {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(READ_BUFFER),
        }
    }

    /// Bytes waiting for the rest of their packet.
    pub fn pending(&self) -> usize {
        self.buf.len()
    }

    pub fn clear(&mut self) {
        self.buf.clear();
    }

    /// Push one read's worth of bytes and call `unit` for every complete unit.
    pub fn push(&mut self, mut bytes: &[u8], unit: &mut dyn FnMut(&[u8])) {
        while !bytes.is_empty() {
            let room = READ_BUFFER.saturating_sub(self.buf.len()).max(1);
            let take = room.min(bytes.len());
            self.buf.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
            self.drain_units(unit);
        }
    }

    fn drain_units(&mut self, unit: &mut dyn FnMut(&[u8])) {
        let Some(start) = self.buf.iter().position(|&b| b == SYNC_BYTE) else {
            self.buf.clear();
            return;
        };
        let whole = (self.buf.len() - start) / TS_PACKET_SIZE * TS_PACKET_SIZE;
        for chunk in self.buf[start..start + whole].chunks(UNIT_SIZE) {
            unit(chunk);
        }
        self.buf.drain(..start + whole);
    }
}

/// Calls `f` for every packet of one datagram exactly as the C# `ProcessDatagram` walks it
/// (`TsStreamMonitor.cs:465-490`): start at [`find_payload_start`] (raw TS or RTP), resync byte by
/// byte when a packet does not start with `0x47`, drop a partial packet at the end.
pub fn for_each_packet(data: &[u8], mut f: impl FnMut(&[u8])) {
    let Some(mut offset) = find_payload_start(data) else {
        return;
    };
    while offset + TS_PACKET_SIZE <= data.len() {
        if data[offset] != SYNC_BYTE {
            offset += 1;
            continue;
        }
        f(&data[offset..offset + TS_PACKET_SIZE]);
        offset += TS_PACKET_SIZE;
    }
}

/// PID of a TS packet (13 bits).
pub fn pid_of(p: &[u8]) -> u16 {
    (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkt(n: u8) -> Vec<u8> {
        let mut p = vec![n; TS_PACKET_SIZE];
        p[0] = SYNC_BYTE;
        p[1] = 0x01;
        p
    }

    fn collect(f: &mut StreamFramer, bytes: &[u8]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        f.push(bytes, &mut |u| out.push(u.to_vec()));
        out
    }

    #[test]
    fn units_of_seven_packets_and_tail_kept() {
        let mut f = StreamFramer::new();
        let data: Vec<u8> = (0..10).flat_map(pkt).collect();
        let units = collect(&mut f, &data[..data.len() - 5]);
        assert_eq!(units.len(), 2);
        assert_eq!(units[0].len(), UNIT_SIZE);
        assert_eq!(units[1].len(), 2 * TS_PACKET_SIZE);
        assert_eq!(f.pending(), TS_PACKET_SIZE - 5);
        let units2 = collect(&mut f, &data[data.len() - 5..]);
        assert_eq!(units2, vec![data[9 * TS_PACKET_SIZE..].to_vec()]);
        let all: Vec<u8> = units.into_iter().chain(units2).flatten().collect();
        assert_eq!(all, data);
    }

    #[test]
    fn garbage_before_sync_skipped() {
        let mut f = StreamFramer::new();
        let mut data = vec![1, 2, 3];
        data.extend(pkt(9));
        let units = collect(&mut f, &data);
        assert_eq!(units, vec![pkt(9)]);
        // no sync at all: buffer dropped
        assert!(collect(&mut f, &[1, 2, 3, 4]).is_empty());
        assert_eq!(f.pending(), 0);
    }

    #[test]
    fn large_push_is_split_like_bounded_reads() {
        let mut f = StreamFramer::new();
        let data: Vec<u8> = (0..200u32).flat_map(|i| pkt(i as u8)).collect();
        let units = collect(&mut f, &data);
        assert!(units
            .iter()
            .all(|u| u.len() % TS_PACKET_SIZE == 0 && u.len() <= UNIT_SIZE));
        assert_eq!(units.concat(), data);
    }

    #[test]
    fn packet_walk_resyncs() {
        let mut d = pkt(1);
        d.extend([0u8, 0]);
        d.extend(pkt(2));
        d.extend([0x47, 0, 0]); // partial
        let mut seen = Vec::new();
        for_each_packet(&d, |p| seen.push(p[4]));
        assert_eq!(seen, vec![1, 2]);
        // not starting with sync and not RTP: dropped whole
        let mut seen = 0;
        for_each_packet(&d[1..], |_| seen += 1);
        assert_eq!(seen, 0);
    }
}
