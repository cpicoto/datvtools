# datvtools plan

Written 2026-12-19 from an inventory of `cpicoto/HiDesReceiver`, branch `feature/rust-port`,
commit `2e8d929` (datvrepeater 0.3.3). Nothing in this plan describes code that was not found
there, except where a section says "new".

## Goal

One command-line receiver per hardware type. Each tunes its hardware using what that hardware
can do and sends an MPEG transport stream to a renderer. The tools share one command-line
shape, one output contract and one status format, so a player, a script or a GUI can drive
any of them the same way.

Out of scope: decoding or displaying video, transmitting, and the repeater controller
(`datvrepeater` and its station logic stay in HiDesReceiver).

One exception, added 2026-12-28: analogue television (`datv-atv`: FM-ATV and AM-ATV, `--standard fm`, `--standard
am` and `--auto` of the receivers that take I/Q from a radio) has no transport stream on the air. They
decode the picture and code it as MPEG-2 so that the output is the same as everywhere else. They still
display nothing.

A second one, added 2027-01-01: Codec 2 voice (`datv-codec2`), which the WW7ATS firmware is to send in channels too
narrow for other sound. No player knows it, so with `--codec2` the receivers decode it and put MP2 in its place. Without
that flag the transport stream stays as received.

## What exists today

All of it is in `rust/` of the source branch, GPL-3.0-or-later, about 97,000 lines in 23
crates and 3 programs. The parts that belong here:

| Source crate | Lines | What it is | Depends on (internal) | Plan |
| --- | --- | --- | --- | --- |
| `datv-ts` | 4,200 | Sans-io MPEG-TS monitor: lock detection, SDT service name | none | Import as is |
| `datv-dvbt` | 8,400 | DVB-T (EN 300 744) receiver, port of OnAir | none | Import as is |
| `datv-dvbt2` | 10,100 | DVB-T2 receiver for the WW7ATS 2K signals | `datv-dvbt` | Import as is |
| `datv-hackrf` | 3,000 | Pure-Rust HackRF USB driver (nusb), DVB-T/T2 receive chain, spectrum, and the `datv-hackrf-rx` program | `datv-dvbt`, `datv-dvbt2` | Import as is |
| `datv-sdr` | 7,400 | LibreSDR/PlutoSky board clients: `/stream.ts` reader, UDP/RTP listener, board status, and the `datv-sdr-rx` program. Also TX, IIOD and pairing | `datv-ts`, `datv-log`, `datv-config`, `datv-core` | Import the receive half only, after cutting the three station dependencies |
| `datv-proto-it9070` | 3,200 | Pure codec for the HiDes HV-110/HV-120 serial protocol | none | Import as is |
| `datv-devices` (`hides_rx`, `transport`) | part of 4,300 | Tokio actor that polls a HiDes receiver over its serial port | `datv-proto-it9070` | Import the receiver actor only |

Two programs already do the job this repository is for:

- `datv-hackrf-rx`: tunes a HackRF (`--freq`, `--bw`, `--standard auto|t|t2`, gains, bias
  tee, ppm), demodulates in software, writes TS to `--udp` or `--ts-out`, prints status as
  text or `--json` lines with a 1024-bin spectrum, decodes or records IQ files, and stops
  with its parent (`--stdin-watch`).
- `datv-sdr-rx`: reads the TS a board already demodulated (`/stream.ts` over HTTP, or UDP/RTP),
  forwards it to one or more UDP outputs, splits programs, and serves a status endpoint.

Staying in HiDesReceiver: `datvrepeater`, `datv-sim`, `datv-replay`, and the station crates
(`datv-core`, `datv-config`, `datv-log`, `datv-nodes`, `datv-web`, `datv-audio`, `datv-iax*`,
`datv-speex-sys`, `datv-obs`, `datv-youtube`, `datv-voicemeeter`, `datv-speech`, `datv-users`,
`datv-dpapi`, `datv-proto-it9500`, and the transmit, relay and HDMI-matrix parts of
`datv-devices` and `datv-sdr`).

### Things the inventory showed that shape the plan

1. **The two existing programs do not agree with each other.** Output is `--udp` and
   `--ts-out` in one and `--udp-out` in the other; status is JSON lines on stdout in one and
   an HTTP endpoint in the other; the parent watchdog is `--stdin-watch` in one and a
   differently named flag in the other. A shared contract has to be designed, not assumed.
2. **`datv-sdr-rx` does not tune.** It reads what the board is already receiving. The board's
   frequency and bandwidth are only reported. A per-hardware tool that "tunes it" needs the
   board's control API added (new).
3. **No HiDes receiver program exists.** The serial protocol and the polling actor exist; how
   the HV-110/HV-120 delivers its transport stream to a computer is not in the Rust code and
   has to be established before that tool is designed.
4. **`datv-sdr` is tied to the station.** Its receive path pulls settings from `datv-config`
   (the C# app's JSON files and Windows paths) and logging from `datv-log`.
5. **The OnAir terms travel with the code.** `datv-dvbt`, `datv-dvbt2` and `datv-hackrf` carry
   OnAir's section 7(b) attribution terms, including showing two attribution lines in
   `--version` and `--help`.
6. **The source is Windows-first.** Its toolchain file names `x86_64-pc-windows-msvc` as the
   target and its CI is one workflow in a C# repository. Linux and macOS support for the
   hardware tools is unproven.

## Architecture

A Cargo workspace. Libraries hold the signal processing and protocols; each program is thin.

```
crates/
  datv-ts              MPEG-TS monitor (imported)
  datv-dvbt            DVB-T receiver (imported)
  datv-dvbt2           DVB-T2 receiver (imported)
  datv-atv             new: analogue FM-ATV and AM-ATV to a transport stream
  datv-codec2          new: Codec 2 voice in a transport stream to MP2 sound
  datv-hackrf          HackRF driver and receive chain (imported, library only)
  datv-proto-it9070    HiDes receiver protocol (imported)
  datv-hides           HiDes receiver actor (imported from datv-devices)
  datv-board           LibreSDR/PlutoSky receive client (imported from datv-sdr, decoupled)
  datv-rtlsdr          new: RTL-SDR driver, on the receive chain of datv-hackrf
  datv-pluto           new: Pluto client (IIOD over TCP), on the receive chain of datv-hackrf
  datv-rx-cli          new: the shared contract (output sinks, status, common flags, attribution)
bins/
  datv-hackrf-rx
  datv-sdr-rx
  datv-hides-rx        new
  datv-rtlsdr-rx       new
  datv-pluto-rx        new
```

### The shared contract (`datv-rx-cli`, new)

Every receiver takes the same flags for the things they have in common and adds its own for
its hardware.

- **Tuning:** `--freq <MHz>`, `--bw <MHz>`, `--standard auto|t|t2` where the hardware allows.
- **Output**, repeatable and combinable: `--udp <ip:port>` (7 TS packets per datagram),
  `--ts-out <file>`, `--stdout` (TS on stdout, for pipes; status then moves to stderr).
- **Status:** one JSON object per line with a documented, versioned schema shared by all
  tools (lock, standard, SNR/MER, TS bitrate, service name from `datv-ts`, and
  hardware-specific fields under one key). Human-readable text by default, `--json` for
  machines, `--status-ms` for the interval.
- **Lifecycle:** `--seconds`, `--stdin-watch`, clean stop on Ctrl+C, and documented exit codes
  (0 stopped, 1 error, 2 bad arguments, 3 device not found).
- **Discovery:** `--list` prints the devices the tool can open.
- **Attribution:** `--version` and `--help` print the OnAir lines when the program links
  OnAir-derived code.

Old flag names stay as hidden aliases so the C# HiDesReceiver app and `datvrepeater`, which
launch these programs today, keep working.

### Renderers

The tools do not render. `docs/RENDERERS.md` gives tested recipes for mpv, ffplay, VLC and OBS
over UDP and over a pipe, including the low-latency options that matter for a live repeater.
A convenience `--play` that starts a player is deliberately left out of the first release.

## Phases

### Phase 0: foundation

Workspace, pinned toolchain, lints, `cargo deny`, CI on Windows, Linux and macOS, licence
files, contributor guide. Nothing imported yet beyond what is needed to prove CI.

### Phase 1: HackRF, end to end

Import `datv-ts`, `datv-dvbt`, `datv-dvbt2`, `datv-hackrf` and `datv-hackrf-rx` unchanged in
behaviour, with their tests and IQ fixtures, recording the source commit. This is the first
tool a user can run. Exit criterion: the imported tests pass in CI on all three systems, and
`datv-hackrf-rx --iq-file` decodes a fixture to the same TS as the source repository.

### Phase 2: the shared contract

Design the contract in `docs/CLI.md` and `docs/STATUS.md`, build `datv-rx-cli`, and move
`datv-hackrf-rx` onto it with the old flags kept as aliases.

### Phase 3: board receiver

Import the receive half of `datv-sdr` as `datv-board` without `datv-config`, `datv-core` or
`datv-log`; bring `datv-sdr-rx` onto the shared contract; add tuning through the board's
control API.

### Phase 4: HiDes receiver

Establish how the HV-110/HV-120 delivers TS, then build `datv-hides-rx` on
`datv-proto-it9070` and the imported actor.

### Phase 5: RTL-SDR receiver

New program on the existing demodulators. An RTL-SDR's usable bandwidth (about 2.4 MHz) fits
the 2 MHz amateur channels and not the 6 MHz one; the tool has to say so.

The driver is pure Rust over `nusb`, as for the HackRF, and not a binding to librtlsdr: the program
stays a single file with nothing to install, and needs no `unsafe`. Both would be GPL-compatible;
the port keeps librtlsdr's copyright lines. The price is that only the tuners ported are supported
(R820T, R820T2, R860, R828D); the E4000, FC0012, FC0013 and FC2580 of older sticks are refused by
name.

### Pluto+ receiver

`datv-pluto-rx` reads I/Q from the radio's own daemon over the network. The client is pure Rust, not a
binding to libiio, for the same reasons as the USB drivers. The price is that a Pluto is only reached
over the network, which its USB port also provides, and not over libiio's own USB protocol.

### Phase 6: public release

Released as 0.5.3, the first public version.

## Testing

- Unit and loopback tests come with the imported crates (`datv-dvbt` has a modulator for
  loopback; `datv-hackrf` decodes IQ fixtures for DVB-T and DVB-T2).
- No test needs hardware. Hardware checks are a written procedure in `docs/TESTING.md`, run by
  hand before a release, with the result recorded in the release notes.
- CI runs format, clippy with warnings denied, tests and `cargo deny` on Windows, Linux and
  macOS. The demodulator crates are built optimised in test profiles; they are too slow
  otherwise.
- Golden outputs: a fixture IQ file must decode to a TS with a known hash, so a refactor that
  changes demodulated bytes is caught.

## Safety and security

- Receive only. No program in this repository keys a transmitter.
- Network: UDP outputs go to the address given and nowhere else; anything that listens binds
  to loopback unless a flag says otherwise.
- Secrets: board pairing tokens come from an environment variable or a file, never from the
  command line, and never appear in status or logs.
- `unsafe` stays denied workspace-wide, as in the source.

## Open decisions

1. **History.** Import as a snapshot with the source commit recorded (assumed here), or carry
   the Git history of the imported paths. History is nicer for blame; it also brings every
   old commit into a repository that is going public.
2. **Single source of truth.** After import, does HiDesReceiver depend on datvtools (Git
   dependency or submodule), or do the two copies diverge? The plan assumes HiDesReceiver
   depends on datvtools once Phase 3 is done.
3. **Program names.** `datv-sdr-rx` is kept for compatibility; `datv-board-rx` or
   `datv-pluto-rx` would say more about the hardware.
4. **More hardware.** Airspy, SDRplay, USRP and LimeSDR are not planned until someone has the
   hardware to test with.
