# datvtools

Command-line receivers for Digital Amateur Television (DATV). Each tool drives one kind of
hardware, tunes it, and delivers an MPEG transport stream (TS) to whatever renders it: `mpv`,
`ffplay`, VLC, OBS, or your own program.

> **Status: early.** `datv-hackrf-rx`, `datv-rtlsdr-rx` and `datv-pluto-rx` are the first
> tools available. See
> [docs/PLAN.md](docs/PLAN.md) for what is planned and the
> [issue tracker](https://github.com/cpicoto/datvtools/issues) for progress.

## Download

Packages for Windows, Linux and macOS are on the
[releases page](https://github.com/cpicoto/datvtools/releases). Each is a single folder with
the programs and the licence files; there is nothing to install. The programs are not
code-signed, so Windows and macOS will warn the first time. USB driver setup is in
[docs/USB-DRIVERS.md](docs/USB-DRIVERS.md).

## The idea

One small program per hardware type. Each uses what that hardware can do, and all of them
share one command-line shape and one output contract:

```
<hardware> --> datv-<hardware>-rx --> MPEG-TS (UDP, file or stdout) --> renderer
                      |
                      +--> status as JSON lines (lock, SNR, bitrate, ...)
```

| Tool | Hardware | Who demodulates | State |
| --- | --- | --- | --- |
| `datv-hackrf-rx` | HackRF One, HackRF Pro | This program (DVB-T and DVB-T2, 1 to 8 MHz, and narrow channels of 12.5 to 667 kHz; analogue FM-ATV as the Icom IC-905 sends it, and AM-ATV) | Tested on Windows 11 with a HackRF Pro; not yet with a HackRF One, or with a radio on Linux or macOS. What was received is in the [changelog](CHANGELOG.md) |
| `datv-sdr-rx` | LibreSDR, PlutoSky, Pluto+ running the WW7ATS DVB-T firmware | The board (the tool reads its TS and reports its status) | Imported ([bins/datv-sdr-rx](bins/datv-sdr-rx)); status over HTTP for now, not yet on the shared contract; not in releases yet; not yet tested with a board from this repository |
| `datv-pluto-rx` | Pluto+ and ADALM-Pluto, with the I/Q daemon of their firmware on | This program, from I/Q read over the network (DVB-T and DVB-T2, 1 to 8 MHz, and narrow channels of 62.5 to 667 kHz; analogue FM-ATV and AM-ATV) | New ([bins/datv-pluto-rx](bins/datv-pluto-rx)) |
| `datv-b210-rx` | Ettus USRP B210 | This program | Planned; the driver choice is open |
| `datv-hides-rx` | HiDes HV-110 / HV-120 | The receiver, which outputs HDMI only (the tool would tune and monitor it over its serial port) | Protocol code exists; the tool is planned |
| `datv-rtlsdr-rx` | RTL-SDR with an R820T, R820T2, R860 or R828D tuner | This program (DVB-T and DVB-T2, 1 to 2 MHz, and narrow channels of 12.5 to 667 kHz; analogue AM-ATV in coarse black and white, without sound) | New ([bins/datv-rtlsdr-rx](bins/datv-rtlsdr-rx)) |

`datv-fake-rx` takes the HackRF receiver's flags and prints generated status, with no
radio, for testing whatever drives the receivers. It is not shipped.

On Windows, `datv-gui.exe` in the package is a desktop application that starts and watches the
receivers; on other systems it has to be [built from source](apps/datv-gui).

The receivers do not decode or display video. They stop at the transport stream on purpose,
so the picture can go to any player, recorder or streaming chain. (Analogue television has no
transport stream on the air; there the receiver makes one.)

## Example

Receive a 2 MHz DVB-T channel on 435.25 MHz and watch it:

```
datv-hackrf-rx --freq 435.25 --bw 2 --udp 127.0.0.1:5600
mpv udp://127.0.0.1:5600
```

With an RTL-SDR, start `datv-rtlsdr-rx` instead; the flags are the same except for the gain.
With a Pluto+ on the network, start `datv-pluto-rx` with its `--host` name or address; its
[README](bins/datv-pluto-rx) says how to turn its I/Q daemon on.

Or let the receiver find out the bandwidth and standard of the signal on that frequency, analogue
FM-ATV and AM-ATV included:

```
datv-hackrf-rx --freq 435.25 --auto --udp 127.0.0.1:5600
```

Receive the analogue FM-ATV of an Icom IC-905 on 1255 MHz:

```
datv-hackrf-rx --freq 1255 --standard fm --udp 127.0.0.1:5600
```

What each radio can do with analogue television is in [docs/CLI.md](docs/CLI.md).

## Building

Requires the Rust toolchain pinned in `rust-toolchain.toml`.

```
cargo build --release
cargo test
```

USB driver setup for Windows, Linux and macOS is in [docs/USB-DRIVERS.md](docs/USB-DRIVERS.md).
Command lines for mpv, ffplay, VLC and OBS are in [docs/RENDERERS.md](docs/RENDERERS.md). The
by-hand checks run with a real radio before each release are in [docs/TESTING.md](docs/TESTING.md).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md), and [AGENTS.md](AGENTS.md) for the short version used
by coding agents. Security problems: [SECURITY.md](SECURITY.md).

## Where the code comes from

The first tools are extracted from the Rust port of
HiDesReceiver (`datvrepeater`, not a public repository), the software that
runs the WW7ATS amateur television repeater. The DVB-T demodulator and the HackRF USB driver
are Rust ports of code from [OnAir SDR](https://on-air.dev); the DVB-T2 receiver is a port of
the WW7ATS DVB-T firmware's receiver and of OnAir's T2 library.

That firmware stands on [tezuka_fw](https://github.com/F5OEO/tezuka_fw) by Evariste Courjaud
(F5OEO) and its contributors, on [Maia SDR](https://maia-sdr.org/) by Daniel Estévez (EA4GPZ),
and on the initial DVB-T port to the LibreSDR by Wade Marshall (W7ITL). See
[NOTICE.md](NOTICE.md) for all credits.

    Based on OnAir by Kristijonas Adomaitis - https://on-air.dev
    OnAir contributors: https://github.com/adswill/OnAir-SDR/blob/main/CONTRIBUTORS.md

## License

GPL-3.0-or-later. See [LICENSE](LICENSE). Code derived from OnAir SDR also carries OnAir's
additional attribution terms under section 7(b) of the GPL; they apply to these programs and
to anything derived from them. See [NOTICE.md](NOTICE.md).

This software is for licensed amateur radio use and for receiving. Follow the rules of your
licence and your country.
