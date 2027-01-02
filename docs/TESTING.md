# Hardware tests

CI needs no hardware and never will: it builds every program on Windows, Linux and macOS and
decodes signals that the tests generate. What only a real radio can show is checked by hand,
with this procedure, before each release.

## When and where the result goes

- Before tagging a release, run the checks for each program in the release on at least one
  system, ideally on Windows, Linux and macOS.
- Record the result in that release's section of [CHANGELOG.md](../CHANGELOG.md), which
  becomes the release notes (see [RELEASING.md](RELEASING.md)). Use the form under
  [Recording a result](#recording-a-result). A check that was not run is written down as not
  run; it is never left out.
- A failure blocks the release until it is fixed or written in the release notes as a known
  problem.

## Recording a result

One line per program and system, in the changelog section:

```
**Hardware checks** (docs/TESTING.md):
- datv-hackrf-rx, Windows 11 x64 (.zip), HackRF One r9 firmware 2024.02.1: H1-H8 pass; H9 not run (no supported DVB-T2 signal); H10 pass
- datv-hackrf-rx, Ubuntu 24.04 x64 (.deb), HackRF One firmware 2024.02.1: H1-H10 pass; .deb udev check pass
```

Say which package was tested (`.zip`, `.tar.gz`, `.deb`), the operating system and version,
the radio, its firmware (`hackrf_info`, or the `[HackRF]` line the program logs at start), and
for each check: pass, fail (with what happened) or not run (with why). Nothing private goes in
the line: no station details, locations or callsigns other than the tester's own if they want.

## datv-hackrf-rx

### What you need

- A HackRF One, its USB cable, and the release package for the system under test, installed
  as a user would install it (unpacked archive, or the `.deb`).
- USB set up as in [USB-DRIVERS.md](USB-DRIVERS.md). On Linux, run the checks as a normal
  user, not root.
- An antenna or a cable for 70 cm, and a **DVB-T** signal in a 2 MHz channel that you are
  allowed to receive: a local amateur TV repeater, or a station you operate yourself under
  your own licence, into an attenuator. For H9, a **DVB-T2** signal of the kind the receiver
  supports, if you can: the WW7ATS DVB-T2 profile (2K FFT, SISO, one PLP carrying a TS,
  16200-bit FEC frames, T2-Base or T2-Lite, 1.7 to 8 MHz). Other DVB-T2 configurations are
  not supported; with only such a signal, record H9 as not run.
- A player for the transport stream (VLC, mpv or ffplay).
- For H6 only: a DC voltmeter. **Nothing that DC could damage may be connected to the antenna
  port while the bias tee is tested**: no preamplifier that is not made for bias-tee power,
  no transmitter, no DC-shorted antenna.

Below, `FREQ` and `BW` are the channel centre in MHz and the bandwidth (for example
`--freq 435.25 --bw 2`).

### Checks

| # | What | How | Passes when |
| --- | --- | --- | --- |
| H1 | Program starts, attribution | `datv-hackrf-rx --version` and `--help` | `--version` shows the release's version number; both show the two OnAir lines. |
| H2 | Radio found | `datv-hackrf-rx --list` with the HackRF plugged in | The HackRF's serial number is listed. Without the radio, nothing is listed and the program ends normally. |
| H3 | Lock on DVB-T | `datv-hackrf-rx --freq FREQ --bw BW --seconds 60` | Within 10 s the status shows `LOCK` with the transmitter's mode (for example `2K QPSK 1/2`), `bad` stays at or near 0, and the TS rate matches the transmitter's. Adjust `--lna`/`--vga` if the input is clipping (`clip` above 0.001) or very low. |
| H4 | Picture over UDP | `datv-hackrf-rx --freq FREQ --bw BW --udp 127.0.0.1:5600` and, in another terminal, `vlc udp://@:5600` (or `ffplay udp://127.0.0.1:5600`) | The transmitted picture and sound play for 5 minutes without freezing. Stop the receiver with Ctrl+C. |
| H5 | File output and JSON status | `datv-hackrf-rx --freq FREQ --bw BW --seconds 30 --json --ts-out rx.ts` | A JSON object is printed about every second with `"ts_locked":true`; `rx.ts` plays in the player; exit code is 0. |
| H6 | Bias tee off on every way out | With the voltmeter on the antenna port: run `datv-hackrf-rx --bias-tee`, then end it with Ctrl+C; repeat ending it with `kill <pid>` (Linux, macOS) or Ctrl+Break (Windows), and with `--seconds 10` | About 3.3 V while running; 0 V within 2 s after each way of ending it; exit code 0 each time. Also note what happens when the terminal window is closed (on Windows the bias tee is known to stay on until the next start). |
| H7 | Unplugged radio | `datv-hackrf-rx --json`, then pull the USB cable | The program ends within about 6 s with `the HackRF stopped sending samples (unplugged?)` and exit code 1. |
| H8 | Record and decode again | `datv-hackrf-rx --freq FREQ --bw BW --record cap.cs8 --seconds 20`, then `datv-hackrf-rx --iq-file cap.cs8 --ts-out cap.ts` | The decode locks like the live run did and `cap.ts` plays. Keep `cap.cs8` only if it may be published; it is useful to attach to a bug report. |
| H9 | Lock on DVB-T2 (supported profile only) | `datv-hackrf-rx --freq FREQ --bw BW --udp 127.0.0.1:5600` (search for both), then again with `--standard t2` added (and `--bw 1.7` for a 1.7 MHz channel); for each run, the player command of H4 | Each run: the status shows `LOCK` with `DVB-T2` and the transmitter's mode, and the picture plays in the player. |
| H10 | Stops with its parent | `datv-hackrf-rx --json --stdin-watch` run from a terminal for 5 minutes, then close its standard input (Ctrl+D on Linux and macOS, Ctrl+Z then Enter on Windows) | It keeps running and printing status for the 5 minutes, then ends within 2 s of the input closing. |
| H11 | Finds the bandwidth by itself | With the signal of H3 on the air: `datv-hackrf-rx --freq FREQ --auto --udp 127.0.0.1:5600`, and the player command of H4. Then switch the transmitter off, change its bandwidth (a narrow one too, if it has them) and switch it on again. Then `--auto` with the transmitter off for 5 minutes, and once with `--bias-tee` and the voltmeter of H6. | The status shows `scanning`, then within 5 s (15 s at 62.5 kHz) the signal's bandwidth and `LOCK`; the picture plays. After the switch-off it goes back to `scanning` within 10 s and then follows the new bandwidth. With `--freq` 2 MHz off the signal it stays at `scanning`. With nothing on the air it stays at `scanning`. `drops` does not grow while it decodes. The antenna power stays on between scanning and decoding and goes off at the end. |
| H12 | Analogue FM-ATV | With an Icom IC-905 in ATV mode, sending a colour picture and speech at low power: `datv-hackrf-rx --freq FREQ --standard fm --udp 127.0.0.1:5600`, and the player command of H4. Repeat with each of its sound subcarriers. | Within 2 s the status shows `LOCK` with the right line standard, `colour` and the subcarrier; picture and sound play for 5 minutes, in step. `drops` does not grow. Note `deviation_mhz` and `sound_deviation_khz` from `--json` in the result. |
| H13 | Analogue AM-ATV | With an AM-ATV transmitter sending a colour picture and speech at low power, `--freq` on its picture carrier: as H12 with `--standard am`. | As H12; `cfo_hz` stays within 100 kHz. Note whether one sideband or both are sent. |
| H14 | Finds analogue television by itself | With the signal of H12, then of H13: the same command with `--auto` in place of `--standard`. Switch the transmitter off and on again, and once to a DVB-T signal on the same frequency. | The status shows `scanning`, then within 3 s `FM-ATV` or `AM-ATV` and `LOCK`; the picture plays. After the switch-off it goes back to `scanning` within 5 s, and it follows the change to DVB-T. |
| H15 | Channels below 62.5 kHz | With a transmitter that sends them, DVB-T2 QPSK 1/2 at 50, 31.25, 25, 12.5 and 5 kHz: `datv-hackrf-rx --freq FREQ --bw BW --ts-out rx.ts --seconds 180`, then the same with `--auto`. Then a 2 MHz signal in place of the 12.5 kHz one while `--auto` runs. | It locks within 30 s (5 kHz: 45 s), `bad` stays at or near 0 and the TS rate matches the transmitter's. Note `cfo_hz` and how it moves, and the highest constellation without loss. After the change it follows to 2 MHz (within 35 s). |

**H15 and R15 have only been run in part** (see the changelog): with QPSK 1/2 test signals of 60 to 90 s, without 5 kHz, without the change to a 2 MHz signal and
without higher constellations.

**H11 has only been run in part** (see 0.2.0 in the changelog): not with a change of bandwidth while running, or with the bias tee.
Note in the result whether the USB port kept up with the 18.29 Msps of the scan (`drops` while
scanning).

For the `.deb` on Linux, also check the package's udev rule: as a normal user, run H3
straight after installing the package with the radio plugged in, and again after unplugging
and plugging the radio in. (H2 is not enough: `--list` does not open the device.)

### When a check fails

Open an issue with the result line, the program's output (run with `RUST_LOG=debug` for
more), and, if it may be published, a short recording made with `--record`.

## datv-rtlsdr-rx

### What you need

As for `datv-hackrf-rx`, with an RTL-SDR in place of the HackRF, and a signal of up to 2 MHz. Name the
stick and its tuner in the result (the `[RTL-SDR]` line the program logs at start).

### Checks

H1 to H11 with `datv-rtlsdr-rx`, numbered R1 to R11, and H13 to H15 as R13 to R15, with these differences:

| # | Difference |
| --- | --- |
| R1 | `--version` also names librtlsdr. |
| R3 | Once without `--gain`, also on a signal strong enough to clip at `--gain 0`; once with a fixed `--gain`. `gain_db` settles within 2 s and `clip` stays below 0.001. |
| R6 | About 4.5 V, and only on sticks with a bias tee; otherwise not run. |
| R7 | The message names the RTL-SDR. |
| R8 | Also decode one recording made with `rtl_sdr -f <hz> -s 2400000`, with `--iq-format cu8`. |
| R11 | The radio is not retuned between scanning and decoding. |
| R13, R14 | AM-ATV only: the picture is coarse and in black and white, and there is no sound. `--standard fm` ends with exit code 1 and names the reason. |

And one of its own:

| # | What | How | Passes when |
| --- | --- | --- | --- |
| R12 | No signal, no finding | `datv-rtlsdr-rx --auto --json --seconds 60` on a frequency with nothing on the air, with and without `--gain 40` | It stays at `scanning`, and `signals` is empty in every line: the stick's own filters are not taken for a channel. |

## datv-pluto-rx

As for `datv-hackrf-rx`, with a Pluto+ or ADALM-Pluto on the network in place of the HackRF. Name the
radio, its firmware and the network between it and the PC in the result. **Its transmitter must be off
the whole time.**

### Checks

H1 to H11 with `datv-pluto-rx --host HOST`, numbered P1 to P11, and H12 to H14 as P14 to P16, with these differences:

| # | Difference |
| --- | --- |
| P6 | Not run: there is no bias tee. |
| P7 | Pull the network cable. The program ends within about 10 s, says that the connection failed or the samples stopped, exit code 1. |
| P11 | `drops` does not grow while it decodes. |
| P14 | Once as it is, where only the sound at 4.5 MHz has to be there, and once with `--bw 17`; note `drops` for both. |

And its own:

| # | What | How | Passes when |
| --- | --- | --- | --- |
| P12 | The network keeps up | `--bw 2`, `--bw 6` and `--bw 8`, 5 minutes each | `drops` stays at 0. |
| P13 | Settings put back | Read the receiver's rate, frequency, bandwidth and gain mode (`iio_attr`) before and after a run ended with `--seconds`, and one ended with Ctrl+C | They are the same. |

## datv-gui

### What you need

The Windows package, unpacked, and the radio and signal of `datv-hackrf-rx`. Another radio as well for G4.
No other program may be using the radios.

### Checks

| # | What | How | Passes when |
| --- | --- | --- | --- |
| G1 | Starts and finds the receivers | Start `datv-gui.exe` from the unpacked folder, by double-click. | The window opens, with no console window, and lists the receivers of the package with its version, and the radio's serial number. |
| G2 | Receives | For the HackRF, options `--freq FREQ --bw BW --udp 127.0.0.1:5600`, Start; the player command of H4. | The row goes from Searching to Locked with the transmitter's mode, as H3; the picture plays for 5 minutes. No console window appears. |
| G3 | Stops the radio | Stop, then Start again, three times. Then the same with `--bias-tee` and the voltmeter of H6. | It says Stopped within 2 s, and locks again each time. The voltage is off after each stop. |
| G4 | Two radios | Start a receiver on each of two radios, with different `--udp` ports. Stop one. | Both lock; the other one goes on. |
| G5 | Log | Log, on a running receiver. Close the Log window. | It shows the command line and the program's messages; the receiver goes on. |
| G6 | Lost radio | Pull the USB cable of a running HackRF. Plug it in, Start again. | Failed, with the reason of H7; then it locks again. |
| G7 | Closing | With a receiver running, close the Receivers window: Cancel, then again: Stop and quit. Then start it once more and end `datv-gui.exe` in the Task Manager. | It asks first. Afterwards no `datv-*-rx.exe` is left in the Task Manager, both times. |

## Other programs

Each new receiver adds its own section here, with the same parts: what you need, numbered
checks with a pass condition each, and what to do on a failure.
