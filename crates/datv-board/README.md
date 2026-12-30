# datv-board

The receive path for LibreSDR / PlutoSky boards running the WW7ATS DVB-T firmware: the board
demodulates, and this crate reads its transport stream (`/stream.ts` over HTTP, or UDP/RTP),
works out lock and the service name with `datv-ts`, re-serves the stream over UDP (whole, or
one program per port), polls the board daemon's `/api/status`, and serves a local status
endpoint. `datv-sdr-rx` is the program built on it.

```rust
use datv_board::rx::{BoardRx, BoardRxConfig};

let mut cfg = BoardRxConfig::http("SDR101", "http://192.0.2.10:8088/stream.ts");
cfg.udp_outputs.push("127.0.0.1:5600".parse()?);
let rx = BoardRx::start(cfg).await?;
```

## Source

Imported as a snapshot from `cpicoto/HiDesReceiver`, branch `feature/rust-port`, commit
`2e8d929` (`rust/crates/datv-sdr`), the receive half only: `src/rx/` and the tests for it.
Left behind: transmit (`tx`, `feeder`), IIOD, board HTTP and pairing.

Changed in the import:

- `BoardRxConfig::from_settings` is gone with its test: it read the C# app's
  `libresdr_<id>.json` through `datv-config`. Programs pass plain values instead.
- No TLS in the HTTP client: the boards speak plain HTTP.
- The status `updated` time is RFC 3339 in UTC (it was local time), without `chrono`, which
  RustSec lists as unmaintained.
- The board address in examples is a documentation address (192.0.2.10, RFC 5737) instead of
  a real LAN address.
- The callsign in the test data is the placeholder `N0CALL` instead of a person's callsign.
- SPDX lines added.

The pairing token rule is kept: it comes from an environment variable or a file, never from
the command line, and is never logged.

## Licence

GPL-3.0-or-later. Not derived from OnAir.
