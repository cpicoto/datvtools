// SPDX-License-Identifier: GPL-3.0-or-later
//! PSI section reassembly across TS packets (port of `TsStreamMonitor.SectionAssembler`, C#:1232-1308).

/// Reassembles PSI sections that span TS packets. A literal port of the C# assembler, including:
/// - no continuity-counter check (a lost packet yields a section that fails its CRC);
/// - bytes after a completed section in a packet *without* `payload_unit_start` are dropped;
/// - a section still incomplete after more than 4096 buffered bytes is abandoned;
/// - `0xFF` where a section would start is stuffing and ends the packet.
#[derive(Debug, Default)]
pub(crate) struct SectionAssembler {
    buffer: Vec<u8>,
    active: bool,
}

impl SectionAssembler {
    /// Feeds the payload of one TS packet (`payload` is non-empty). Completed sections, CRC not
    /// yet checked, are appended to `done`.
    pub(crate) fn push(&mut self, payload: &[u8], pusi: bool, done: &mut Vec<Vec<u8>>) {
        if !pusi {
            if self.active {
                self.buffer.extend_from_slice(payload);
                self.try_complete(done);
            }
            return;
        }

        let Some((&pointer, rest)) = payload.split_first() else {
            return;
        };
        let pointer = usize::from(pointer);
        // Bytes before the pointer field target finish the previous section.
        if self.active {
            self.buffer
                .extend_from_slice(&rest[..pointer.min(rest.len())]);
            self.try_complete(done);
        }

        self.buffer.clear();
        self.active = false;
        let mut cursor = pointer;
        // A packet can hold the tail of one section plus several new ones; 0xFF is stuffing.
        while cursor < rest.len() && rest[cursor] != 0xFF {
            self.buffer.clear();
            self.buffer.extend_from_slice(&rest[cursor..]);
            match self.section_length() {
                Some(len) if self.buffer.len() >= len => {
                    done.push(self.buffer[..len].to_vec());
                    self.buffer.clear();
                    cursor += len;
                }
                _ => {
                    self.active = true; // section continues in the next packet
                    break;
                }
            }
        }
    }

    fn section_length(&self) -> Option<usize> {
        (self.buffer.len() >= 3)
            .then(|| ((usize::from(self.buffer[1] & 0x0F) << 8) | usize::from(self.buffer[2])) + 3)
    }

    fn try_complete(&mut self, done: &mut Vec<Vec<u8>>) {
        match self.section_length() {
            Some(len) if self.buffer.len() >= len => {
                done.push(self.buffer[..len].to_vec());
                self.buffer.clear();
                self.active = false;
            }
            _ if self.buffer.len() > 4096 => {
                self.buffer.clear();
                self.active = false;
            }
            _ => {}
        }
    }
}
