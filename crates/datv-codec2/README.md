# datv-codec2

Codec 2 voice in an MPEG transport stream: decodes it and puts MP2 sound in its place, which any player plays.
Used by [`datv-hackrf-rx`](../../bins/datv-hackrf-rx), [`datv-rtlsdr-rx`](../../bins/datv-rtlsdr-rx) and
[`datv-pluto-rx`](../../bins/datv-pluto-rx) (`--codec2`). Nothing here encodes Codec 2 or transmits.

## The decoder

`codec.rs` and `tables.rs` are a Rust port of the decoder of [Codec 2](https://github.com/drowe67/codec2) by David Rowe
and contributors, at commit 19e36ba, for 3200, 2400, 1600, 1400, 1300 and 1200 bit/s. 700C is another decoder
and is not ported.

- **Why not the C library:** the workspace has no `unsafe` code, which calling C needs, and no C compiler to install.
- **Why not the `codec2` crate** (0.3.1): its sound differs clearly from that of the C decoder (8 to 19 dB
  signal to difference).
- **How near this one is:** on three speech samples of the Codec 2 project the difference is mostly 75 to 98 dB below the
  signal in every second, in some seconds of 1300 bit/s 46 to 60 dB. `tests/reference.rs` checks each mode against
  the C decoder's output.

Licence: as source, these two files are LGPL-2.1-only like the original ([LICENSE-LGPL-2.1](LICENSE-LGPL-2.1)). Compiled
into the programs they are under the GPL, version 3 or later, by section 3 of that licence. The rest is GPL-3.0-or-later.

## In the transport stream

As agreed for the tezuka firmware. The PMT lists the voice with stream type 0x06 and the registration descriptor
`05 04 57 43 32 41` ("WC2A", not registered with anyone). Each packet on its PID holds one PES packet, stream ID
0xBD, with a time stamp for its first voice sample and one unit of 170 bytes, big-endian:

| Bytes | What |
| --- | --- |
| 0 | High four bits: version, 1. Low: 1 talking, 2 last unit of the transmission, 4 test station (shown as `_TEST` behind the call sign) |
| 1 | Mode, numbered as in the C library: 3200 = 0, 2400 = 1, 1600 = 2, 1400 = 3, 1300 = 4, 1200 = 5, 700C = 8 |
| 2 | Codec frames in this unit: 19, 26, 19, 22, 24, 26, 44 at most, in the order above |
| 3 | 0 |
| 4-7 | Number of the first frame, from 0 at the start of each transmission |
| 8-13 | Call sign in base 40, the first character least significant, as in M17 |
| 14-169 | The frames, most significant bit first, one behind the other without gaps, then zeros |

The MP2 (48 kHz, one channel, 128 kbit/s) goes out on the same PID with its own time stamps. Lost frames become
silence. `gen` makes such streams for the tests, from frames encoded elsewhere.

`cargo run -p datv-codec2 --example c2dec -- 0 in.bit out.raw` decodes a file written by `c2enc 3200`.
