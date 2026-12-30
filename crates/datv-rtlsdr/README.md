# datv-rtlsdr

RTL-SDR receiver for datvtools: a pure-Rust USB driver (nusb, no librtlsdr) as the input of the
receive chain of [`datv-hackrf`](../datv-hackrf), with its demodulators and its search for signals.

- `device`: the RTL2832U, and finding and opening a stick.
- `r82xx`: the R820T, R820T2, R860 and R828D tuners, the RTL-SDR Blog V4 included. The E4000, FC0012,
  FC0013 and FC2580 of older sticks are refused by name.
- `agc`: automatic gain, from the level of the samples.
- `receiver`: settings, status, and the receiver itself.

## Radio setup

Always 2.4 Msps, tuned to the middle of the channel, with the tuner's 2.43 MHz filter. 2.4 Msps is a
whole fraction of the stick's 28.8 MHz clock, so the rate is exact, and the fastest rate at which
these sticks are known not to lose samples. It holds a channel of 2 MHz (1.9 MHz occupied) with some
noise on both sides. The tuner works with an intermediate frequency, so there is no DC spike to keep
out of the channel; the converter's own offset, about half a step, is taken out before decoding.

AM-ATV is the exception: tuned 0.8 MHz above the picture carrier, 1.9 MHz of one sideband fit. That is a
coarse picture in black and white; the colour and the sound are farther away. FM-ATV does not fit at all.

## Licence

The driver is a port of librtlsdr 2.0.1 (GPL-2.0-or-later; see [NOTICE.md](../../NOTICE.md)). The
receive chain it links makes the whole GPL-3.0-or-later with OnAir's additional terms ([ADDITIONAL-TERMS.md](ADDITIONAL-TERMS.md)):

    Based on OnAir by Kristijonas Adomaitis - https://on-air.dev
    OnAir contributors: https://github.com/adswill/OnAir-SDR/blob/main/CONTRIBUTORS.md
