# datv-rtlsdr-rx

Receives DVB-T, DVB-T2 or, coarsely, analogue AM-ATV with an RTL-SDR, or decodes an IQ recording, and writes the transport stream
to a file or sends it over UDP.

```
datv-rtlsdr-rx --list
datv-rtlsdr-rx --freq 435.25 --bw 2 --udp 127.0.0.1:5600   # TS to OBS / VLC
datv-rtlsdr-rx --freq 1265 --auto                          # find the bandwidth and standard
datv-rtlsdr-rx --freq 435.25 --bw 0.333 --gain 30          # a 333 kHz channel, fixed gain
datv-rtlsdr-rx --freq 439.25 --standard am                 # analogue AM-ATV, on its picture carrier
datv-rtlsdr-rx --record cap.cs8 --seconds 20               # also keep the raw samples
datv-rtlsdr-rx --iq-file cap.cs8 --ts-out cap.ts           # decode a recording
datv-rtlsdr-rx --iq-file cap.bin --iq-format cu8           # one made with rtl_sdr -s 2400000
```

What differs from [`datv-hackrf-rx`](../datv-hackrf-rx):

| | `datv-rtlsdr-rx` | `datv-hackrf-rx` |
| --- | --- | --- |
| Channels | 12.5 to 667 kHz, 1 to 2 MHz | the same, and up to 8 MHz |
| Frequency | 28.8 to 1766 MHz | 1 MHz to 6 GHz |
| Gain | `--gain` -21 to 49.6 dB; left out, it follows the input level | `--lna`, `--vga`, `--amp` |
| `--offset-khz` | 0: there is no DC spike | 1750 |
| Recordings | 2.4 Msps | 9.14 Msps, or as `--bw` gives |
| Analogue AM-ATV | a coarse picture in black and white, no sound | colour and sound |
| Analogue FM-ATV | no: it is wider than an RTL-SDR takes in | yes |
| No radio | exit code 3 | exit code 1 |

The flags are described in [docs/CLI.md](../../docs/CLI.md), the JSON status in
[docs/STATUS.md](../../docs/STATUS.md), the USB driver setup in
[docs/USB-DRIVERS.md](../../docs/USB-DRIVERS.md). The driver is
[`datv-rtlsdr`](../../crates/datv-rtlsdr).

Without `--gain` the program sets the gain from the level of the samples, not with the tuner's own gain
control, which overloads the stick on a strong signal. With `--gain`, `clip` above 0.001 means it is
too high. If a narrow channel does not lock, the stick's clock may be too far off: see "Narrow
channels" in docs/CLI.md for `--ppm`.

## Licence

GPL-3.0-or-later with OnAir's additional terms ([ADDITIONAL-TERMS.md](ADDITIONAL-TERMS.md)):

    Based on OnAir by Kristijonas Adomaitis - https://on-air.dev
    OnAir contributors: https://github.com/adswill/OnAir-SDR/blob/main/CONTRIBUTORS.md
