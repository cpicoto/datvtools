# Command-line contract

> **Agreed.** Not all of it is implemented yet: `datv-hackrf-rx` does what the
> "Today" notes say (including `--describe`), and `datv-rx-cli` builds the rest. Where this document and a
> program disagree, the program is what runs today, and the "Today" notes say so.

Every receiver in this repository takes the same flags for what receivers have in common, and
adds its own for its hardware. Other programs start these tools and parse their output, so the
flags are an interface: a flag is never renamed, removed, or given a new meaning. New things
are added. The status lines are specified in [STATUS.md](STATUS.md).

## Common flags

A receiver supports the flags of each group that applies to its hardware. A flag a receiver
does not support is an error (exit code 2), not silently ignored.

### Tuning

| Flag | Value | Default | Meaning |
| --- | --- | --- | --- |
| `--freq` | MHz | per tool | Channel centre. |
| `--bw` | MHz | `2` | Channel bandwidth. |
| `--standard` | `auto`, `t`, `t2` | `auto` | DVB-T, DVB-T2, or search for both. Only where the hardware can do more than one. The receivers that take I/Q from a radio also have `fm` and `am` (see Analogue FM-ATV and AM-ATV); with `--auto`, `auto` looks for those too. |

A receiver that cannot tune (it only reports what its hardware receives) leaves these out
until it can.

#### Narrow channels

`--bw` also takes the narrow channels of the tezuka firmware: `0.0625`, `0.125`, `0.25`,
`0.333`, `0.5` and `0.667` (62.5 to 667 kHz; `0.333` is 1/3 MHz and `0.667` 2/3 MHz exactly, and
any value within 1 kHz of one of them names it). Firmware up to v0.3.24-dvbt.13 sends 32, 64, 128
and 256 kHz instead; those are no longer received, use datvtools 0.2.0 for them. The firmware sends DVB-T and DVB-T2 in them, and `auto` looks for both. No
broadcast receiver takes them; the transmitter has to send them.

In `datv-hackrf-rx` (the first receiver to have them):

- The radio runs at 9.14 Msps for all of them, as for a 2 MHz channel, so the usual
  `--offset-khz` still keeps the DC spike out of the channel.
- How far off frequency a channel still locks: about 8 % of its width either side (62.5 kHz:
  5 kHz; 125 kHz: 10 kHz; 333 kHz: 27 kHz), measured at a strong synthetic signal. At 435 MHz,
  5 kHz is 11 ppm, which two radios can be apart, so at 62.5 kHz set `--ppm` first: lock a
  wide channel of the same transmitter, then add −`cfo_hz` ÷ the frequency in MHz (from its
  status) to `--ppm`.
- A symbol lasts 5.5 ms at 333 kHz and 30 ms at 62.5 kHz (2K, guard interval 1/32), so the
  receiver takes seconds to lock at 62.5 kHz.
- A DVB-T2 frame is as many samples in every channel, so it lasts 0.19 s at 333 kHz and 1 s at
  62.5 kHz with the firmware's defaults. The transport stream comes out a frame at a time, so a
  player needs a buffer of more than one frame.

In `datv-rtlsdr-rx` the same limits apply. It samples at 2.4 Msps for every channel, tuned to its
middle: the supported tuners leave no DC spike there, so `--offset-khz` is 0 by default. That holds
channels of up to 2 MHz; a wider `--bw` is refused.

In `datv-pluto-rx` they apply too. It samples at 4.57 Msps for all narrow channels, tuned to the middle.

##### 5 to 50 kHz

`datv-hackrf-rx` and `datv-rtlsdr-rx` also take `0.005`, `0.0125`, `0.025`, `0.03125` and `0.05` (5, 12.5, 25, 31.25 and 50 kHz; any value within
0.5 kHz of one of them names it), as DVB-T and DVB-T2 at the same 8/7 of the width. `datv-pluto-rx` refuses them. Those
from 12.5 kHz up were received off the air from a USRP B210 with QPSK 1/2 (see the [changelog](../CHANGELOG.md)); the limits below are from
generated signals. The tezuka firmware did not send these widths when this was written.

**5 kHz** was received from generated signals only. It is for speech with a low-bitrate codec:

| DVB-T2 at 5 kHz, 2K, guard interval 1/32, PP4, code rate 1/2 | 8 data symbols, 6.3 s a frame | 24 data symbols, 12.2 s a frame |
| --- | --- | --- |
| QPSK | 2.2 kbit/s | 2.9 kbit/s |
| 16-QAM | 4.4 kbit/s | 5.7 kbit/s |
| 64-QAM | 6.7 kbit/s | 9.1 kbit/s |
| 256-QAM | 10.0 kbit/s | 12.0 kbit/s |

The transport stream comes a frame at a time, so sound is late by at least a frame. DVB-T has 3.8 kbit/s with QPSK 1/2 and guard
interval 1/32, and takes about a minute to lock. The carriers are 2.8 Hz apart. The clock drift of a HackRF Pro and of an RTL-SDR,
measured at 448 MHz against a USRP B210 in 90 s recordings (1.7 Hz, and 18 to 24 Hz while the stick warmed up), was put on
generated signals at 25 and 15 dB SNR. The HackRF's did no harm. With the stick's, DVB-T2 took one frame more to lock, and 256-QAM
at 15 dB lost about one FEC block in 100 in one of two runs; the other constellations lost nothing. A clock that wanders by 3 Hz each way
in 10 s is too much.

- **Off frequency.** The radio's samples show where the signal is, and the receiver goes there: up to 14 ppm off (17.7 kHz at 1262 MHz,
  6.1 kHz at 435 MHz; 5 kHz at least), in every one of these widths. If two radios are farther apart, set `--ppm` as above.
  That is more than such a channel is wide: of several that near, the one nearest to `--freq` is received.
  With `--bw` this takes 2 s, during which nothing is decoded; `--auto` knows it from the scan.
- **It is slow.** A DVB-T2 frame lasts up to 5 s at 12.5 kHz and 2.5 s at 25 kHz, and the transport stream comes a
  frame at a time. DVB-T2 locks after one or two frames; DVB-T takes 23 to 31 s at 12.5 kHz and half that at 25 kHz.
  When a DVB-T signal at 12.5 kHz ends, the status shows `LOCK` for some 8 s more and counts the noise as bad packets.
- **It carries little.** At 12.5 kHz (2K, guard interval 1/32), DVB-T QPSK 1/2 has 9.4 kbit/s. DVB-T2 at 256-QAM 5/6 has
  about a fifth of what it has at 62.5 kHz: some 59 kbit/s.
- **Clocks must be steady.** The carriers are 7 Hz apart at 12.5 kHz. With a generated clock that wanders by 3 Hz each way in 10 s,
  DVB-T at 12.5 kHz still received QPSK without loss, but lost packets from 16-QAM up; with 9.5 Hz it did not lock.
  DVB-T2 received every constellation at code rates up to 2/3 with both, so prefer it. Fast phase noise is worse: an oscillator
  line 0.3 Hz wide broke 64-QAM and 256-QAM in DVB-T2 at 12.5 kHz, not QPSK and 16-QAM.

#### Finding the bandwidth (`--auto`)

| Flag | Meaning |
| --- | --- |
| `--auto` | Find the bandwidth and standard of the DVB-T or DVB-T2 signal on `--freq`, decode it, and look again when it goes away. Runs until stopped. |

In `datv-hackrf-rx` (the first receiver to have it):

- **One frequency.** Only a signal centred on `--freq` is decoded: up to 50 kHz off, and up to 8 % of
  its width for a narrow one (62.5 kHz: 5 kHz), which is what two radios can be apart and what the
  demodulators follow. Signals elsewhere are left alone, however strong. A signal that moves off
  `--freq` while it is decoded is dropped at 1.2 times that distance.
- **Scan.** The radio runs at 18.29 Msps, which holds a channel of any width with some noise on both
  sides. A recording may hold less: one made with `--bw 2` shows channels up to about 2.5 MHz. A
  signal counts once it is seen in two spectra in a row, 0.25 s each.
- **Scan with a view** (`--view-from`, `--view-to`; `datv-hackrf-rx` only). The radio takes in no more than
  the view, and the widest channel that fits in it around `--freq` (at least 2 MHz) with the noise
  beside it: 9.14 Msps and a 7 MHz filter for a view of 2 MHz, never more than without a view. A
  wider signal may not be found. This keeps strong signals outside the view from the converter, as far
  as the filter can, and halves the load on USB and the processor. In noise alone it finds no weaker
  signals. How a signal is decoded does not change.
- **What it finds.** Blocks with the flat top and steep edges of OFDM, as wide as a channel of
  0.0625, 0.125, 0.25, 0.333, 0.5, 0.667, 1, 1.5, 1.7, 2, 2.5, 3, 4, 5, 6, 7 or 8 MHz; in
  `datv-hackrf-rx` and `datv-rtlsdr-rx` also 0.005, 0.0125, 0.025, 0.03125 and 0.05 MHz, but those only within 14 ppm of `--freq`
  (5 kHz at least). Other
  bandwidths need `--bw`. All it finds is in the `signals` of the status
  ([STATUS.md](STATUS.md)), with or without `--auto`.
  Analogue television is told from them by its sync pulses, and goes first: see Analogue FM-ATV and
  AM-ATV.
- **Decode.** The radio is set up for that one channel as if it had been asked for, except that
  from 4 MHz up it is tuned farther off than `--offset-khz`, and runs faster if it must, to
  keep the DC spike outside the channel. The width does not tell DVB-T from DVB-T2 (except
  1.7 MHz, DVB-T2 only): the demodulators do.
- **No lock** within 3 s (narrow channels: up to 10 s at 62.5 kHz, three times that when the 8K
  mode is seen; 50 s at 12.5 kHz, 125 s at 5 kHz): the next bandwidth that fits the width is tried. Below 62.5 kHz it also gives up when
  the signal is not seen for 3 s, so that a wider one that takes its place is not kept waiting. A signal that did not lock is
  tried again after 10 s at the earliest.
- **Signal gone:** 5 s without lock and it scans again, so it follows a transmitter that changes its
  bandwidth.

With other flags:

| Flag | With `--auto` |
| --- | --- |
| `--bw` | Does not limit what is found. With `--iq-file` it says at which rate the recording was made, as without `--auto`; with a radio it has no effect. |
| `--standard` | `t`, `t2`, `fm` or `am` limits what is tried: `t` passes over 1.7 MHz channels. |
| `--iq-file` | Works. `--freq`, `--bw` and `--offset-khz` say how the recording was made; the channel can have any width. A recording is no radio: every attempt starts where the signal was found, so a short recording is enough and none of the signal is lost. With `--realtime`, or from a pipe, it is played once, as a radio would receive it. |
| `--record` | Refused (exit code 2): the radio changes its rate and tuning, and one file cannot hold that. Record without `--auto` and decode the file with it. |
| `--ts-out`, `--udp` | As without. They carry whatever is being decoded; the next signal's stream follows the last one's. |
| `--seconds` | As without: from the start, scanning included. |

Limits, from synthetic signals (the measurement is in `crates/datv-hackrf/tests/detect.rs`):

- Found in every spectrum from a signal-to-noise ratio of 0 dB in the channel (3 dB over the
  noise in the spectrum).
- The centre is off by 0.8 % of the width at most at 62.5 kHz (measured at 64 kHz), 0.5 % or less
  above. A channel locks within about 8 %.
- A signal that leaves no noise visible beside it in the spectrum is not found. That matters for
  recordings: one made with the default settings for 7 or 8 MHz does not hold the noise on
  both sides.
- Left out: a signal at the mirror image of one of the same width that is 15 dB stronger or more
  (the radio's I/Q image), and one within five widths of such a signal that is 25 dB stronger
  or more (a transmitter's spurious copies). A real signal in such a place is missed.
- Left out too: a block less than 6 dB high that fills three quarters or more of the sampled band
  around the radio's tuning, as the radio's own noise has that shape. It can only hide a weak 7 or
  8 MHz signal, and only when `--auto` is not scanning with a radio.
- Overlapping signals, and a narrow channel on the DC spike of a recording, are not found.

In `datv-rtlsdr-rx` it works the same, with these differences: the radio stays at 2.4 Msps on `--freq`
and is never interrupted, except that it is tuned 0.8 MHz up for AM-ATV; channels of up to 2 MHz are found; `--iq-file` is always a recording at
2.4 Msps, so `--bw` has no effect.

In `datv-pluto-rx` it works as in `datv-hackrf-rx`, with these differences: the scan runs at 13.71 Msps,
tuned to `--freq`; samples lost while scanning are not counted.

#### Analogue FM-ATV and AM-ATV

`datv-hackrf-rx`, `datv-pluto-rx` and `datv-rtlsdr-rx` receive analogue television and make a transport
stream of it: MPEG-2 video at 720 x 480 or 720 x 576, interlaced, and MP2 sound.

- `--standard fm`: FM-ATV as the Icom IC-905 sends it, NTSC or PAL. `--freq` is the middle of the
  channel.
- `--standard am`: AM-ATV, NTSC or PAL, with one sideband cut (as broadcast television was) or both whole,
  negative or positive modulation. `--freq` is the **picture carrier**, not the middle of the channel;
  it is found within 100 kHz.
- `--auto` recognizes both on `--freq`, besides DVB-T and DVB-T2. With `--standard fm` or `am` it
  looks for that one only. Without `--auto`, `--standard auto` stays with DVB-T and DVB-T2.

What each radio can do:

| | HackRF | Pluto+ | RTL-SDR |
| --- | --- | --- | --- |
| FM-ATV | Yes: 20 Msps, 17 MHz wide | Yes: 13.71 Msps, 12 MHz wide. The sound at 4.5 MHz fits; at 6.5 MHz, the IC-905's usual one, it is lost, and at 6.0 MHz it may be: set the transmitter to 4.5 MHz. Or `--standard fm --bw 17` takes it in, at 20 Msps: 640 Mbit/s, which few networks carry without losses. | **No.** It takes in 2.4 MHz, and the signal is several times as wide. `--standard fm` is refused (exit code 1), and `--auto` does not find it. |
| AM-ATV | Yes: 20 Msps | Yes: 9.14 Msps, 293 Mbit/s | **Coarse, in black and white, without sound:** about 1.9 MHz of the picture fits, neither the colour nor the sound carrier. |

| Flag | Value | Default | Meaning |
| --- | --- | --- | --- |
| `--bw` | MHz | with `fm`: `17`, Pluto+ `12` | Width of the channel filter for `fm`, 4 to 18 (Pluto+: 17). The IC-905 has 17, 10 and 5. A narrower one lets weaker signals through, at the cost of detail, colour and sound: the sound at 6.5 MHz needs more than 13. Refused with `am` (exit code 2; `datv-rtlsdr-rx` ignores it). |
| `--offset-khz` | kHz | `0` with `fm`; with `am` `-1750` HackRF, `2900` Pluto+, `800` RTL-SDR | As elsewhere; the signal has to stay inside what the radio takes in. With `fm` the DC offset of the radio is measured and taken out. |
| `--atv-sound` | `auto`, `off`, MHz | `auto` | How far the sound is above the picture: whichever is there of 6.5, 6.0 and (NTSC only) 4.5 MHz, with `am` 5.5 too; none; or the given one, 4 to 8 MHz. Has to match the transmitter's setting. |
| `--atv-kbps` | kbit/s | `10000` | Bit rate of the video, 2000 to 15000. The whole stream has a constant 1.05 times that plus 400. |

- **Finding it.** Between two looks for DVB signals, 12 ms are searched for sync pulses at the line rate of
  NTSC or PAL. They have to be there twice in a row, a quarter of a second apart. The radio is then set up
  as in the table, and 3 s without a picture end the reception: it scans again. FM needs 8 MHz of what
  the radio takes in while it scans; with `--view-from` and `--view-to` that can be less.
- **Weak FM signals.** While there is no picture, a channel filter wider than 11 MHz takes turns with one of
  10 MHz, 0.4 s and 0.8 s: that needs about 1 dB less signal, and leaves out the sound at 6.5 MHz. The wide one comes
  back when the picture is 20 dB over its noise. `filter_mhz` in the status says which is in use. A picture
  takes less signal than its sound.
- A HackRF runs at 20 Msps, the most it does: its USB port has to keep up with 40 Mbyte/s (`drops` in
  the status).
- `--iq-file` has to be a recording at the rate and offset the same program uses for that standard, as
  `--record` makes. With `--auto` alone it is one made with `--bw`, as for the digital ones; analogue
  signals in it are decoded as far as they fit, which at 9.14 Msps leaves out the sound at 6.0 MHz.
- NTSC or PAL, the polarity and, for FM, the deviation are measured. SECAM and AM sound are not
  supported.
- NTSC is taken to have its black level at 7.5 IRE, as in North America. A source without that setup
  loses a little of its darkest grey.
- The delay from the air to the stream is about 0.15 s, plus the player's own.
- `--atv-sound` and `--atv-kbps` need `--standard fm`, `--standard am`, or `--auto` without `t` or
  `t2` (exit code 2).

### Output

Outputs are repeatable and combine freely; with none, the receiver still receives and reports
status.

| Flag | Value | Meaning |
| --- | --- | --- |
| `--udp` | `ip:port` | Send the TS as UDP datagrams of up to 7 packets (1316 bytes), fewer when fewer are ready. A receiver that forwards datagrams it received (`datv-sdr-rx` with a UDP input) sends them as they came, RTP header included. Repeatable. Send errors are not failures (nobody listening yet is normal). |
| `--ts-out` | path | Write the TS to a file (created or truncated). A failed write ends the receiver with exit code 1. Refused if it names an input file or another output. |
| `--codec2` | | Decode Codec 2 voice and put MP2 sound in its place (see below). Off by default: the TS goes out as received. `datv-hackrf-rx`, `datv-rtlsdr-rx` and `datv-pluto-rx`. |

Today: `datv-hackrf-rx` accepts one `--udp`.

#### Codec 2 voice (`--codec2`)

At 12.5 kHz and below there is little room for sound, so the tezuka firmware is to send voice there in
[Codec 2](https://github.com/drowe67/codec2), at 3200 bit/s or less. No player knows it in a transport stream. With
`--codec2` the receiver decodes it, and any player plays the result: MP2, 48 kHz, one channel, 128 kbit/s, on the same PID.

- Everything else in the stream stays as it is, except that the PMT says MP2. A stream without Codec 2 voice comes out
  byte for byte as without the flag. The flag works with every bandwidth, `--auto`, `--iq-file` and all outputs.
- Modes: 3200, 2400, 1600, 1400, 1300 and 1200 bit/s. 700C is not decoded: a warning says so, and there is no sound.
- The call sign and mode of each transmission are written to standard error as it starts.
- Voice that was lost on the air becomes silence of the same length, up to 30 s.
- A DVB-T2 frame at 12.5 kHz holds some seconds of voice, which come out at once. Give the player a buffer longer
  than a frame: up to 5 s there, up to 12 s at 5 kHz.
- A program table (PAT or PMT) has to fit in one packet.

How the voice is packed in the stream is in the [README of `datv-codec2`](../crates/datv-codec2/README.md).

`--stdout` (the TS on standard output, the status moved to standard error) is reserved: no
receiver takes it until someone needs a pipe where `--ts-out` on a named pipe does not work
(Windows; see [RENDERERS.md](RENDERERS.md)). Adding it later changes nothing else. Multicast
options such as a TTL are left out the same way until needed.

### Status

| Flag | Value | Default | Meaning |
| --- | --- | --- | --- |
| `--json` | | off | Status as JSON lines ([STATUS.md](STATUS.md)) instead of text for people. |
| `--status-ms` | ms | `1000` | Interval between status lines, clamped to 100..60000. |
| `--view-from`, `--view-to` | MHz | everything | The frequencies in the `spectrum` of the status, `--freq` between them. Both or neither. What the radio does not take in is left out (`spectrum` is `null` when that is all of it), so check `center_mhz` and `span_mhz`. `datv-hackrf-rx` only. |

The text format is for people and may change at any time; programs use `--json`.

### Lifecycle

| Flag | Value | Meaning |
| --- | --- | --- |
| `--seconds` | s | Stop after this long; `0` (default) runs until stopped. |
| `--stdin-watch` | | Stop when standard input closes: the receiver stops with the program that started it, even when that program is killed. |

Every receiver stops cleanly (the hardware is told to stop, antenna power goes off, files are
flushed, exit code 0) on Ctrl+C, Ctrl+Break, SIGTERM and SIGHUP, at the end of `--seconds`,
when standard input closes under `--stdin-watch`, and when a recording given as input ends.
A second Ctrl+C at least 5 s after the first ends the program at once with exit code 130.

### Discovery and description

| Flag | Meaning |
| --- | --- |
| `--list` | Print the devices this receiver can open, one per line, and exit 0 (also when there are none). With `--json`, one JSON object per device: `{"serial": "...", "name": "...", "bus": "..."}` plus device-specific fields. |
| `--describe` | Print one JSON document describing the receiver and its flags, and exit 0 (see below). |
| `--version`, `--help` | As usual. A receiver that links OnAir-derived code prints both OnAir attribution lines in both; a test enforces it. |

Today: `--list` has a JSON form in `datv-hackrf-rx`, `datv-rtlsdr-rx`, `datv-fake-rx` and `datv-pluto-rx`,
which looks for one radio, at `--host`. `--describe` exists in `datv-hackrf-rx`, `datv-rtlsdr-rx`, `datv-pluto-rx` and `datv-fake-rx`, and arrives in `datv-sdr-rx` with its JSON status lines.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | Stopped as asked (see Lifecycle), or `--list`, `--describe`, `--help`, `--version`. |
| 1 | Failed while running, or the run was incomplete: the device was lost, an output could not be written, an input could not be read, a recording was cut short. The reason is the last line on standard error. |
| 2 | Bad command line (unknown flag, bad value, conflicting flags). Nothing was opened. One kept exception: `datv-sdr-rx --probe-two-clients` exits 2 when its verdict is anything but "both receive". |
| 3 | The device was not found or could not be opened (missing, busy, no permission). |
| 130 | Forced stop: a second Ctrl+C after the clean stop hung. |

Today: `datv-hackrf-rx` exits 1 when the HackRF is not found, and `datv-sdr-rx` uses 0 and 1
(and 2 for bad arguments and the probe verdict above). `datv-rtlsdr-rx` and `datv-pluto-rx` use 3; for the others it
arrives with `datv-rx-cli`. Nothing known depends on today's 1: the C#
HiDesReceiver app only checks whether the receiver has exited, never its exit code. A program
that starts these tools should treat any code other than 0 as failure and read standard error
for the reason.

## Standard streams

- **stdout:** status lines (text, or JSON with `--json`), the output of `--list` and
  `--describe`. Every receiver reports its status this way, so a description needs no field
  saying where the status comes from.
- **stderr:** log messages for people (`RUST_LOG` filters them) and the error that ended the
  program. Not an interface.
- **stdin:** watched under `--stdin-watch`. Reserved for commands while running
  ([GUI-PLAN.md](GUI-PLAN.md), G5); until a receiver supports those, anything written there is
  read and ignored.

## The description document (`--describe`)

One JSON object, so that a GUI or a script can build its controls from the receiver itself
([GUI-PLAN.md](GUI-PLAN.md)). It is generated from the same definitions as the command line,
so it cannot drift from the real flags.

```json
{
  "describe_version": 1,
  "name": "datv-hackrf-rx",
  "version": "0.2.0",
  "hardware": "HackRF One",
  "status_version": 1,
  "parameters": [
    {"flag": "--freq", "type": "number", "unit": "MHz", "min": 1, "max": 6000, "default": 435.25, "live": false, "help": "Channel centre"},
    {"flag": "--lna", "type": "integer", "unit": "dB", "min": 0, "max": 40, "step": 8, "default": 32, "live": false, "help": "LNA gain"},
    {"flag": "--standard", "type": "choice", "choices": ["auto", "t", "t2"], "default": "auto", "live": false, "help": "Standard"},
    {"flag": "--bias-tee", "type": "switch", "default": false, "live": false, "help": "Antenna power"}
  ],
  "outputs": ["udp", "ts-out"],
  "status": {"spectrum": true, "constellation": false}
}
```

- `type` is one of `number`, `integer`, `choice`, `switch`, `text`, `path`, `address`.
- `min`, `max`, `step`, `unit` and `choices` appear when they apply. `default` is absent for a
  flag without one.
- `live` is true when the value can be changed while running (none can today).
- Only parameters a user would set appear; `--describe`, `--list`, `--help`, `--version`,
  `--json` and `--stdin-watch` do not.
- `outputs` lists any of `"udp"`, `"ts-out"` (and `"stdout"` once a receiver takes it).
- Fields are only ever added. `describe_version` changes only if a field's meaning has to
  change, which this contract does not expect.

## Compatibility: names kept as hidden aliases

Programs in the field start these tools with today's names. When a receiver moves onto
`datv-rx-cli`, each old name keeps working as a hidden alias (not shown in `--help`), covered
by a test:

| Program | Old name | Contract name | Who uses it |
| --- | --- | --- | --- |
| `datv-sdr-rx` | `--udp-out` | `--udp` | The `datv-sdr` README; scripts |
| `datv-sdr-rx` | `--exit-on-stdin-eof` | `--stdin-watch` | The `datv-sdr` README; scripts |
| `datv-hackrf-rx` | none: every flag it has is already a contract name or stays as its own hardware flag | | The C# HiDesReceiver app passes `--freq --bw --standard --lna --vga --amp --bias-tee --offset-khz --ppm --serial --json --status-ms --stdin-watch --udp` |

Hardware flags stay with the receiver that has them (for `datv-hackrf-rx`: `--lna`, `--vga`,
`--amp`, `--bias-tee`, `--offset-khz`, `--ppm`, `--serial`, `--iq-file`, `--iq-format`,
`--realtime`, `--record`, `--auto`, `--atv-sound`, `--atv-kbps`, `--codec2`; for `datv-rtlsdr-rx` the same with `--gain` in place of `--lna`,
`--vga` and `--amp`; for `datv-pluto-rx` as for `datv-rtlsdr-rx`, with `--host` and `--input` in place of
`--serial` and `--bias-tee`; for `datv-sdr-rx`: `--board-id`, `--url`, `--udp-listen`,
`--program-forward`, `--status-listen` and the rest). `datv-sdr-rx` keeps its
HTTP status endpoint and its `{"event": ...}` lines, and adds the JSON status lines.

## Decided in review

1. `--stdout`: reserved, not built until needed (see Output).
2. Exit code 3 for "device not found": adopted; nothing relies on today's 1.
3. Multicast TTL (`--udp-ttl`): left out until needed.
