# DVB-T on the PortaPack

A DVB-T receiver that runs on a HackRF Pro with a PortaPack, with no PC. Receive only, like the
rest of this repository.

    Based on OnAir by Kristijonas Adomaitis - https://on-air.dev
    OnAir contributors: https://github.com/adswill/OnAir-SDR/blob/main/CONTRIBUTORS.md

**State:** the app builds into PortaPack Mayhem for the HackRF Pro, and its parts work on
generated signals on a PC and under QEMU. **It has not run on a radio yet.**

## What it does

- Receives DVB-T in channels of 32, 64, 128, 256 and 333 kHz: 2K, non-hierarchical, every guard
  interval, QPSK to 64-QAM, every code rate, up to 40 carriers off frequency.
- Shows the mode, the modulation error ratio (MER), the frequency offset, packet counts and the
  name of the service.
- Shows H.264 video as still pictures: each keyframe, as fast as the time left by reception
  allows. No motion and no sound.
- Records the transport stream to `/DVBT` on the SD card, for VLC or any other player.

DVB-T2, H.265 pictures and channels of 1 MHz and wider are not handled.

## Installing

Take a checkout of [mayhem-firmware](https://github.com/portapack-mayhem/mayhem-firmware) with
its submodules (`hackrf` and `hackrf/firmware/libopencm3`), at commit `d2be3bcf` or near it, and
its compiler (arm-none-eabi-gcc 9; 13 does not build it).

    python3 mayhem/install.py <mayhem-firmware>
    cmake -G Ninja -DBOARD=PRALINE <mayhem-firmware>    # in an empty folder
    ninja firmware

That gives `firmware/portapack-mayhem-firmware.bin`. Put it on the SD card in `/FIRMWARE` and
flash it from the PortaPack's Utilities, Flash Utility, or write it from a PC with
`hackrf_spiflash -w`. Only for the HackRF Pro: never flash it to a HackRF One. To go back, flash
the official Mayhem release for the Pro the same way.

## Using it

Receive, DVB-T RX. Set the frequency to the middle of the channel and choose its width; nothing
finds the width by itself. Start with the amplifier off, LNA 32 and VGA 20 and look for the
highest MER. QPSK 1/2 needs a MER of about 4 dB, 64-QAM 7/8 about 24. "slow" on the third line
counts the times the processor could not keep up: use a narrower channel or a lighter mode.

## How it is made

`core/` is integer C++ for the HackRF's Cortex-M4, with no heap and no hardware access:

- `front.hpp`: from the radio's samples to the channel's native rate (width x 8/7).
- `dvbt_rx`, `viterbi`, `outer`: samples in, 188-byte packets out. The 2048-point transform is
  Mayhem's own (`firmware/common/dab`), so building needs a checkout of Mayhem.
- `h264`: the I slices of an H.264 stream, in 10 KB. Progressive 4:2:0 8-bit video up to 1920
  wide, CAVLC and CABAC, 4x4 and 8x8 transforms, scaling matrices. No deblocking. Streams that
  refresh by intra blocks instead of keyframes give no picture.
- `picture`, `rings.hpp`: finds the video in the packets and shrinks its pictures to the screen.

`mayhem/` is the app: `proc_dvbt_rx` for the M4 and `external/dvbt_rx` for the screen, and
`install.py`, which puts them into a Mayhem checkout.

## Testing

    cargo build --release --manifest-path test/gen/Cargo.toml
    test/build.sh <mayhem-firmware> /tmp/host
    test/matrix.sh test/gen/target/release/gen /tmp/host

`gen` is `datv-dvbt`'s modulator with noise, a frequency offset and a clock error added, rounded
to 8 bits. `host` decodes and compares every packet with what was sent.

    bench/run.sh <mayhem-firmware> test/gen/target/release/gen 3 0 0 10

counts Cortex-M4 instructions under QEMU for a guard interval (0 to 3), constellation (0 to 2),
code rate (0 to 4) and signal to noise ratio.

    OVER=2 test/matrix.sh <gen> /tmp/host "0 0 0 8 3 5 600"

does the same from samples as the radio gives them, at 2, 4 or 8 times the native rate.

    test/h264.sh

decodes 14 generated H.264 streams and compares every sample of every keyframe with FFmpeg's
decoder. `test/picture.cpp` turns a transport stream into what the screen would show, and
`bench/picture.sh <file.ts>` counts instructions a picture. I_PCM macroblocks have no test:
x264 does not make them.

## What fits

Instructions, of a processor that runs at 200 MHz. An instruction takes somewhat more than a
cycle on average, so treat anything above about 130 million as doubtful until a radio has shown
it.

| Mode | A symbol | 256 kHz | 333 kHz |
| --- | --- | --- | --- |
| QPSK 1/2, guard 1/4 | 0.85 million | 125 million/s | 164 million/s |
| QPSK 1/2, guard 1/32 | 0.85 million | 146 million/s | 191 million/s |
| QPSK 3/4, guard 1/32 | 1.11 million | 182 million/s | 238 million/s |
| 16-QAM 1/2, guard 1/32 | 1.45 million | 230 million/s | 300 million/s |

The channel filter is included: 29 million a second at 256 kHz and 38 at 333. At 128 kHz and
below every mode in the table fits. 1 MHz and wider does not.

A 720 x 576 picture takes about 33 million instructions and a 1280 x 720 one about 50, out of
what reception leaves: well under a second at 128 kHz, a second or more at 256.

Memory: the receiver takes 71 KB, packets for the pictures and the SD card 12 KB, and the
picture decoder and its rows 18 KB of the 64 KB meant for code, behind the 40 KB image. That
fits the HackRF Pro and not the HackRF One.

## Known limits

- A clock error of 25 ppm loses 64-QAM 7/8; 10 ppm is fine in the modes tested.
- 8K, 4K and hierarchical modes are not handled.
