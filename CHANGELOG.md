# Changelog

Each release has a section here; the release workflow publishes that section as the release
notes. Newest first.

## Unreleased

- **datv-hackrf-rx and datv-rtlsdr-rx receive channels of 12.5, 25, 31.25 and 50 kHz**, DVB-T and DVB-T2: `--bw 0.0125`, `0.025`,
  `0.03125` or `0.05`, and `--auto` finds them. The signal may be up to 14 ppm off (6.1 kHz at 435 MHz), more than the demodulators follow in so
  narrow a channel: the receiver looks where it is and goes there. Lock takes seconds with DVB-T2 and up to half a minute with
  DVB-T; docs/CLI.md has the limits. The other widths are found and decoded as before; while it scans, `--auto`
  takes about twice the processor time for its spectra (17 % of one core instead of 8 % on the computer it was measured on, `datv-hackrf-rx`).
  The Pluto+ receiver does not take the new widths.

  Off the air at 448 MHz, QPSK 1/2 test signals of a minute or more from a USRP B210, each once with `--bw` and once with `--auto`: a
  HackRF lost no packet in DVB-T2 at all four widths and DVB-T at 12.5 kHz (12 to 25 dB SNR). An RTL-SDR decoded all of them too; its
  signal came and went by 5 to 10 dB, and when it fell to about 1 dB or less it lost 24 of 687 packets in one run at 31.25 kHz and most in one of three at
  25 kHz, and 8 of 412 in one at 12.5 kHz. DVB-T2 locked in 2 to 5 s from 50 to 25 kHz and in about 10 s at 12.5 kHz, DVB-T at
  12.5 kHz in 30 s. **Not tested with a radio:** other constellations and code rates, DVB-T above 12.5 kHz, video and sound in these
  widths, and a transmitter other than the B210.
- `datv-hackrf-rx --list --json` prints one JSON object per HackRF, as the other receivers do. Without
  `--json` the list is as before.
- **A desktop application, `datv-gui.exe`, in the Windows packages.** It finds the receivers beside it and
  their radios, starts and stops any number of them, and shows lock, SNR, bit rate and messages. Options are
  typed as on the command line. It needs Microsoft's WebView2 runtime, which Windows 11 has. On Linux and macOS
  it can be built from source (`apps/datv-gui`).

- **datv-hackrf-rx and datv-rtlsdr-rx receive 5 kHz channels too**, DVB-T and DVB-T2: `--bw 0.005`, and `--auto` finds them. DVB-T2 at
  code rate 1/2 carries 2 to 12 kbit/s there, a frame of 6 to 12 s at a time: enough for speech, not for a conversation. Received from
  generated signals only, among them some with the clock drift that the two radios showed in recordings. **Not tested with a radio.**
- **Strong signals next to a very narrow channel disturb it less.** The last filter in front of the demodulator let some of what lies
  just beside the channel through: in `datv-rtlsdr-rx` at 12.5, 25 and 50 kHz. Every other width is filtered as before.
- **New flag `--codec2`** in datv-hackrf-rx, datv-rtlsdr-rx and datv-pluto-rx: Codec 2 voice in the transport stream is
  decoded and sent on as MP2 sound, which any player plays. It is for voice in channels of 12.5 kHz and less, which
  the tezuka firmware is to send. Modes from 3200 to 1200 bit/s; not 700C. Without the flag the transport stream stays as received.
  The status names such sound "Codec 2". **Tested with generated signals only**, at 12.5 kHz with 3200 and 1300 bit/s: no
  transmitter sends it yet.

## 0.5.4

- **DVB-T2: weaker signals decode.** The LDPC decoder now uses a close approximation of sum-product instead of
  normalised min-sum, the demapper exact soft bits instead of the max-log ones, and the channel estimate from the P2
  pilots is smoothed over the carriers, by as much as the echoes on the channel allow. With generated signals this takes
  about 1.4 dB less for 256-QAM 1/2 and 0.4 dB less for 64-QAM 5/6 and 256-QAM 5/6. The SNR in the status reads up to
  0.5 dB higher, because the channel estimate has less error of its own. With a good signal decoding takes 15 to 35 %
  longer than in 0.5.3; near the limit it takes about as long as before or less. A computer
  that only just kept up with a 7 or 8 MHz DVB-T2 channel may lose samples: watch `drops` in the status.
- A DVB-T2 echo that comes 330 samples late at guard interval 1/4 no longer breaks 64-QAM 2/3.

**Hardware checks** (docs/TESTING.md): HackRF Pro, Windows 11 x64, DVB-T2 at 437.75 MHz from a board with the tezuka
firmware, old and new receiver a few seconds each on the same transmission near the limit. 2 MHz 256-QAM 1/2: 1770 good
and 2712 bad packets before, 6470 and 0 now; 1 dB weaker, 45 and 2952 before, 3339 and 440 now. 2 MHz 64-QAM 5/6: 7126 and
5960 before, 13264 and 1288 now. 256-QAM 5/6 at 26 dB: 137,854 packets, none lost. These were made with a trial build,
before the smoothing adapted to the echoes; this version then received 256-QAM 5/6 at 62.5 kHz, 1 MHz and 2 MHz for 2.5 to
5 s at a time without a loss. **Not tested with a radio:** the last change to this release, which makes the decoder threads
wait less for each other and does not change what is decoded; reception for longer than a few seconds; RTL-SDR and Pluto+
with this decoder; channels under 1 MHz near the limit; Linux and macOS.

## 0.5.3

`NOTICE.md` and the README credit the authors of the firmware that the DVB-T2 receiver comes from:
Evariste Courjaud (F5OEO) and the other tezuka_fw contributors, Daniel Estévez (EA4GPZ) for Maia SDR,
and Wade Marshall (W7ITL) for the initial DVB-T port to the LibreSDR. The programs are the same as in
0.5.2.

## 0.5.2

The packages now carry the licence texts of the third-party code in the programs, in
`third-party-licenses/`. The programs receive as in 0.5.1.

- `--version` shows OnAir's attribution word for word on a line of its own, as `--help` already did.
- The programs no longer contain `chrono`, a date library that is no longer maintained and that they did not
  use. No crate they use has a known vulnerability (RustSec, 2026-12-29).

**Hardware checks** (docs/TESTING.md), made with the released 0.5.1 programs, not with this version:
- datv-hackrf-rx and datv-rtlsdr-rx, Windows 11 x64 (.zip), HackRF Pro and RTL-SDR (NESDR SMArt v5) at the
  same time with `--auto` on 1262.5 MHz, DVB-T2 256-QAM sent by a board with the tezuka firmware, about 25 s for
  each setting at 23 to 30 dB SNR: 62.5 kHz at 1/2 to 5/6 with guard interval 1/32, and 5/6 with 1/4; 125 kHz at
  5/6 with 1/32. Neither receiver lost a packet, except as a signal started, stopped or changed.
- **Not tested with a radio:** 256-QAM at 250 kHz and up, and with guard intervals 1/16 and 1/8; the Pluto+ with
  this decoder; Linux and macOS.

Packages: Windows (x64, ARM64), Linux (x64, ARM64, also as `.deb`) and macOS (Apple silicon,
Intel). The Windows and macOS programs are not code-signed.

## 0.5.1

Better reception of narrow DVB-T2, above all 256-QAM at 62.5 kHz. The flags and the JSON status are as in
0.5.0.

- **DVB-T2: a transmitter whose clock wanders slowly no longer breaks high modes in narrow channels.** The
  carrier offset is now followed on every OFDM symbol instead of once per frame, which lasts up to 1 s at
  62.5 kHz. With a generated 62.5 kHz 256-QAM 2/3 signal and a clock that wanders by 19 Hz, 172 of 264
  FEC blocks were lost before and none now. Off the air with a HackRF at 1262.5 MHz, 80 s each: 256-QAM
  3/5 lost 0.3 % of the packets (33 % with 0.5.0), 2/3 lost 0.5 % (44 %), 1/2 none.
- **DVB-T2 in the channels under 1 MHz: the receiver follows changes within a frame.** The channel was
  measured at the start of each frame only; now the pilots of the whole frame correct it, and the phase
  is followed within each symbol. With generated 62.5 kHz signals (28 dB SNR), 256-QAM 3/4 to 5/6 lost 5 to
  16 % of the FEC blocks when the level changed by 1 dB each way in 4 s, and none now. Off the air with a HackRF
  at 1262.5 MHz, 30 to 40 s for each rate at 24 to 25 dB SNR, no rate from 1/2 to 5/6 lost a block; the same
  recordings through 0.5.0 lose 19 % (1/2) to 71 % (5/6). This second change does not touch channels of
  1 MHz and up; the first one applies to every width.

**Hardware checks** (docs/TESTING.md):
- datv-hackrf-rx, Windows 11 x64 (built from source, with a change that also stores the samples), HackRF
  Pro with `--auto` on 1262.5 MHz, DVB-T2 at 62.5 kHz with guard interval 1/32 sent by a board with the tezuka
  firmware. 256-QAM 1/2, 3/5, 2/3, 3/4, 4/5 and 5/6: no lost blocks, 609 to 903 blocks each. 5/6 again with
  the pilot pattern PP7, 295 kbit/s in place of 282: 3 of 1496 blocks lost. Later transmissions of 5/6: 8 of
  8295. The first and last seconds of each transmission are not counted; blocks are lost there. After that the
  decoder was corrected for long guard intervals; it was then run on the recordings of all these transmissions,
  with the same result to within a block, but not live again.
- The same HackRF with the first change alone, which is all that channels of 1 MHz and up get: DVB-T2 QPSK 1/2
  at 2, 3, 5 and 6 MHz and QPSK 5/6 at 1 MHz, 15 to 45 s each. Packets were lost only as a signal started or
  stopped, and once at 6 MHz when the PC lost samples.
- **Not tested with a radio:** 256-QAM in any channel but 62.5 kHz; the second change at 125 to 667 kHz and with
  guard intervals other than 1/32; and this version with the Pluto+ or RTL-SDR (they share the decoder), on
  Linux or on macOS.

Packages: Windows (x64, ARM64), Linux (x64, ARM64, also as `.deb`) and macOS (Apple silicon,
Intel). The Windows and macOS programs are not code-signed.

## 0.5.0

datvtools now also receives with a Pluto+ over the network, and decodes analogue television (FM-ATV and
AM-ATV).

- **New: `datv-pluto-rx`**, a receiver for the Pluto+ and ADALM-Pluto with the flags of
  `datv-hackrf-rx`. It reads the radio's I/Q samples over the network, with nothing to install: DVB-T and
  DVB-T2 in channels of 62.5 kHz to 8 MHz, `--auto`, recordings, UDP and file output, JSON status.
  `--host` names the radio (`plutoplus.local` if left out). The WW7ATS DVB-T firmware keeps the daemon it
  needs off until told otherwise: see [its README](bins/datv-pluto-rx/README.md).
- It never touches the transmitter, refuses to change the sample rate of a radio with that firmware
  while it transmits, and puts the radio's settings back at the end.
- **`datv-hackrf-rx`: only the wanted part of the spectrum.** `--view-from` and `--view-to` (MHz, around
  `--freq`) limit the `spectrum` of the JSON status to that range, in 1024 bins or more, so it is also finer.
  With `--auto` the radio then takes in only what the range needs while it looks for a signal: with a
  2 MHz range, 9.14 Msps and a 7 MHz filter in place of 18.29 Msps and 14 MHz. Signals wider than the
  range (and than 2 MHz) may then not be found. Without the two flags nothing changes.
- **Analogue television: FM-ATV** as the Icom IC-905 sends it, **and AM-ATV**, NTSC or PAL. The receivers
  make a transport stream with MPEG-2 video (720 x 480 or 720 x 576) and MP2 sound, so players and OBS
  take it like the digital modes. **FM-ATV is checked off the air with a HackRF; the rest with generated
  signals only: see the hardware checks.**
  - `--auto` now recognizes both on the set frequency, besides DVB-T and DVB-T2. `--standard fm` and
    `--standard am` ask for one of them; for AM, `--freq` is the picture carrier.
  - `datv-hackrf-rx`: both, in colour, with sound.
  - `datv-pluto-rx`: both, in colour. FM is taken in 12 MHz wide, so the IC-905's usual sound at 6.5 MHz
    is lost: set it to 4.5 MHz, or use `--standard fm --bw 17` if the network keeps up.
  - `datv-rtlsdr-rx`: AM only, coarse, in black and white and without sound. FM-ATV is wider than an
    RTL-SDR can take in and is refused.
  - A weak FM signal that gives no picture with the wide channel filter is tried with one of 10 MHz.
  - New flags: `--atv-sound` and `--atv-kbps`. The JSON status has `hardware.atv` for such a signal, and
    `standard` can be `FM-ATV` or `AM-ATV`. To keep `--auto` to the digital modes, use `--standard t`
    or `t2`. See "Analogue FM-ATV and AM-ATV" in [docs/CLI.md](docs/CLI.md).
- All receivers: searching a wide channel takes less of the PC. With a strong narrower signal inside
  an 8 MHz channel the search took longer than the samples lasted, and samples were lost.

**Hardware checks** (docs/TESTING.md):
- datv-pluto-rx, Windows 11 x64 (built from source), Pluto+ with firmware tezuka-v0.3.24-dvbt.14 over a
  local network, on 435.25 MHz, where a signal changed its width about every 12 seconds. With `--auto` it
  decoded DVB-T at 62.5 kHz and 1 MHz, and DVB-T2 at 125 kHz, 333 kHz, 1.7 MHz and 2 MHz; at 1 MHz 5620
  packets without a bad one. Most bad packets came as a signal ended. Both inputs, a fixed gain and a
  recording work, and a second program is refused while one receives. The radio's settings were as before
  after each run.
- datv-pluto-rx with an 8 MHz channel and other signals inside it: no lost samples beside signals of 125 to
  333 kHz up to 27 dB over the noise. Beside a 2 MHz signal, 11 of about 12600 buffers were lost in three
  minutes. The search has been made about three times as fast there since, which is **tested with generated
  signals only**. A loss shows as `dropped_transfers` in the status.
- **Not tested with a radio:** other widths, a long unbroken reception, the ADALM-Pluto, Linux and macOS, and
  reception while the radio transmits. The other receivers use the faster search too; they were not run
  with a radio again since.
- Analogue television, Windows 11 x64 (built from source), HackRF Pro with `--amp`, 5665 MHz: live FM-ATV
  (NTSC, 8 MHz deviation, sound at 6.5 MHz) with `--standard fm` and with `--auto`, locked throughout, no
  dropped samples, picture and sound clean, SNR 33 dB. From a recording of a signal a few dB over the noise
  the picture decodes with the 10 MHz filter, without sound. **Not tested with a radio:** AM-ATV, PAL, an
  Icom IC-905, and any of it with the Pluto+ or RTL-SDR.
- datv-hackrf-rx, Windows 11 x64 (built from source), HackRF Pro, scanning on 437.75 MHz without a view and
  with views of 2 and 4.5 MHz: 18.29, 9.14 and 13.71 Msps, the spectrum as asked for, no dropped samples.
  With the 2 MHz view half the processor time and 3.5 dB less input; the noise in the channel was the
  same. **Not tested with a radio:** locking on a signal with a view.

Packages: Windows (x64, ARM64), Linux (x64, ARM64, also as `.deb`) and macOS (Apple silicon,
Intel). The Windows and macOS programs are not code-signed.

## 0.4.0

datvtools now also receives with an RTL-SDR stick.

- **New: `datv-rtlsdr-rx`**, a receiver for RTL-SDR sticks with the flags of `datv-hackrf-rx`: DVB-T
  and DVB-T2, `--auto`, recordings, UDP and file output, JSON status. Channels of 62.5 kHz to 2 MHz
  between 28.8 and 1766 MHz; wider channels do not fit an RTL-SDR and are refused. Needs a stick with
  an R820T, R820T2, R860 or R828D tuner, which nearly all have. Its JSON status keeps the fields only
  this hardware has under `hardware` (docs/STATUS.md).
- The gain is automatic, or fixed with `--gain`. With `--bw`, some packets are bad in the first second,
  while it settles.
- On Windows the stick needs the WinUSB driver (docs/USB-DRIVERS.md). The Debian package lets a normal
  user open an RTL-SDR.
- `datv-hackrf-rx` works as in 0.3.0. Its receive code is now shared with the new program.

**Hardware checks** (docs/TESTING.md):
- datv-rtlsdr-rx, Windows 11 x64 (built from source), Nooelec NESDR SMArt v5 (R820T2), receiving a
  333 kHz DVB-T2 signal (2K, 16-QAM 5/6) on 437.75 MHz: found with `--auto` and decoded with `--bw`,
  no dropped samples, SNR 21 dB. No bad packets once locked with `--auto`; with `--bw`, 176 in the
  first second, while the automatic gain settles, and 176 as the signal went off. The longest
  unbroken reception was 138 seconds. No false finding on frequencies without a signal.
  Also DVB-T2 at 125 kHz (64-QAM 5/6) with `--auto` and at 62.5 kHz (256-QAM 3/5) with `--bw`,
  without a bad packet.
- **Not tested with a radio:** DVB-T, the other channel widths, the bias tee, unplugging the stick,
  other tuners, Linux, macOS and Windows ARM64, and the packages themselves. `datv-hackrf-rx` was not
  run with a HackRF again since 0.3.0; its tests on recordings and generated signals pass unchanged.

Packages: Windows (x64, ARM64), Linux (x64, ARM64, also as `.deb`) and macOS (Apple silicon,
Intel). The Windows and macOS programs are not code-signed.

## 0.3.0

`--auto` now stays on the frequency it is given, and the channels below 1 MHz have new widths. Both
change how 0.2.0 behaved: read this before updating a program that starts `datv-hackrf-rx`.

**`datv-hackrf-rx`**

- The channels below 1 MHz are now 62.5, 125, 250, 333, 500 and 667 kHz: `--bw 0.0625`, `0.125`,
  `0.25`, `0.333`, `0.5` and `0.667`, for DVB-T and DVB-T2, as the next tezuka firmware sends them.
  **Removed: 32, 64, 128 and 256 kHz** (`--bw 0.032`, `0.064`, `0.128`, `0.256`), which are refused
  now. Firmware up to v0.3.24-dvbt.13 still sends those; use 0.2.0 for it.
- **`--auto` stays on `--freq`.** It finds out only the bandwidth and the standard, and never decodes
  a signal on another frequency, however strong. In 0.2.0 it took the strongest signal from about
  5 MHz below `--freq` to 8.5 MHz above. `frequency_mhz` in the status is now always `--freq`.

**Hardware checks** (docs/TESTING.md):
- datv-hackrf-rx, Windows 11 x64 (built from source), HackRF Pro firmware v2.4.0, receiving a USRP
  B210 on 435.25 MHz over small antennas: DVB-T and DVB-T2 (QPSK 1/2) at all six narrow widths and at
  1 MHz, with `--bw` and with `--auto`, and at 2 MHz with `--auto`. No bad packets, no dropped
  samples. `--auto` left alone a stronger signal 0.7 MHz away and a transmitter 2.5 MHz away, and
  followed a change from 250 kHz DVB-T to 500 kHz DVB-T2. H1 to H11 not run again since 0.2.0.
- The signals came from this repository's own generators: **not yet received from a board with the new
  tezuka firmware.**
- **Not tested with a radio:** Linux, macOS and Windows ARM64, the packages themselves, and a
  HackRF One.

Packages: Windows (x64, ARM64), Linux (x64, ARM64, also as `.deb`) and macOS (Apple silicon,
Intel). The Windows and macOS programs are not code-signed.

## 0.2.0

The receiver can now find the signal by itself, and it receives DVB-T up to 8 MHz in real time.

- Debian packages (`.deb`) for Linux x64 and ARM64: the programs in `/usr/bin`, the licence
  files, and a udev rule so a normal user can open the HackRF. Needs glibc 2.35 or newer
  (Ubuntu 22.04, Debian 12).

**`datv-hackrf-rx`**

- `--auto` finds the signal: it scans around `--freq`, decodes the strongest DVB-T or DVB-T2 signal
  at its own frequency and bandwidth (32 kHz to 8 MHz), and scans again when it goes away. It
  works on recordings too. See "Finding the signal" in [docs/CLI.md](docs/CLI.md) for its range
  and limits.
- The JSON status has a `signals` array: the DVB-T and DVB-T2 signals found in the input, each with
  its centre, width, level and the bandwidths that fit ([docs/STATUS.md](docs/STATUS.md)).
- `--describe` prints a JSON description of the program and its parameters (types, units,
  ranges, choices, defaults), generated from the command-line definitions, for a GUI or a
  script to build its controls from.
- `kill` (SIGTERM), a closed terminal (SIGHUP) and Ctrl+Break on Windows now stop the radio
  cleanly and turn the bias tee off, as Ctrl+C does.
- The bias tee is turned off again when the radio accepts the settings but refuses to start
  receiving.
- Narrow channels of 32, 64, 128, 256 and 333 kHz (`--bw 0.032` to `--bw 0.333`), as
  the tezuka firmware sends them. The radio runs at 9.36 Msps (9.14 at 333 kHz). See "Narrow channels" in
  [docs/CLI.md](docs/CLI.md) for how far off frequency they still lock.
- DVB-T2 in the narrow channels of 32 to 333 kHz too, as the tezuka firmware (branch
  `feat/narrowband-t2`) sends it. `--standard auto` now looks for both standards there, and
  `--standard t2` is accepted. The carrier search reaches the whole guard band, and the times
  that depend on the frame length allow for frames of 2 s.
- DVB-T is received in real time up to 8 MHz: the decoder works on several processor cores and
  about four times faster (before, it fell behind from 4 or 5 MHz on, dropped samples and lost
  the signal). The received stream is the same.
- After losing a DVB-T signal, the receiver could lock onto noise and stay there. It now gives
  up a lock that brings no transmission parameters and searches again.
- `datv-hackrf-rx` rides out longer pauses of the PC without losing samples: about 0.4 s of the USB
  reader (was 0.1 s) and 3.7 s of the decoder (was 0.7 s) at 9.14 Msps.
- Still open: closing the Windows console window ends the program before it can turn the
  bias tee off. The next start turns it off (or on, with `--bias-tee`) again.

**Tested with a radio:** Windows 11 x64 and a HackRF Pro (firmware v2.4.0), at 435.25 MHz, built
from the same receiver code as this release. 107 runs with two transmitters, DVB-T and DVB-T2:

- DVB-T from 32 kHz to 3 MHz and at 5, 6 and 8 MHz; DVB-T2 from 128 kHz to 3 MHz; 21 of the runs
  with `--auto`.
- No samples dropped and no USB errors in any run. With enough gain and signal, all decoded without
  a bad packet but one, which had a burst of 12.
- On a HackRF Pro, `--lna` has three steps only: 0 and 8 are the same, 16 and 24, and 32 and 40.

**Hardware checks** (docs/TESTING.md):
- datv-hackrf-rx, Windows 11 x64 (built from source), HackRF Pro firmware v2.4.0: H1, H2 and H10
  pass; H3 and H9 pass for lock and packet errors (H9 without looking at the picture); H5 in part
  (status and file, not played); H11 in part (found 128 kHz to 8 MHz with `--freq` on the signal,
  5 minutes without a signal stayed at scanning; not run: off frequency, a change of bandwidth
  while running, the bias tee); H4, H6, H7 and H8 not run.
- **Not tested with a radio:** Linux, macOS and Windows ARM64, the packages themselves, and a
  HackRF One.

Packages: Windows (x64, ARM64), Linux (x64, ARM64, also as `.deb`) and macOS (Apple silicon,
Intel). The Windows and macOS programs are not code-signed.

## 0.1.0

First release. One program, extracted from the Rust port of HiDesReceiver.

**`datv-hackrf-rx`**: HackRF One receiver for DVB-T and DVB-T2.

- Tunes the radio (`--freq`, `--bw` from 1 to 8 MHz, gains, bias tee, ppm) and demodulates in
  software; `--standard auto` searches for DVB-T and DVB-T2 together.
- Writes the transport stream to UDP (`--udp`) or a file (`--ts-out`).
- Status as text or JSON lines (`--json`), with the input spectrum.
- Records raw samples (`--record`) and decodes recordings (`--iq-file`).
- Pure-Rust USB driver: no libhackrf to install. See `docs/USB-DRIVERS.md` for the operating
  system side.

Fixed since the code was imported: Ctrl+C now stops the radio cleanly and turns the bias tee
off; an unplugged HackRF ends the program with an error; an output path equal to the input
recording is refused; write and read errors are reported instead of ignored.

**Tested:** automated tests on Windows, Linux and macOS, including decoding synthetic DVB-T
and DVB-T2 signals. **Not tested with a radio for this release**: reception from a real
HackRF, and the USB driver instructions, have not been checked on any system.

Packages: Windows (x64, ARM64), Linux (x64, ARM64) and macOS (Apple silicon, Intel). The
Windows and macOS programs are not code-signed.
