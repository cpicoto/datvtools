# datv-hackrf

HackRF One receiver for datvtools: a pure-Rust USB driver (nusb, no libhackrf) and the
chain HackRF -> front end -> [`datv-dvbt`](../datv-dvbt) or [`datv-dvbt2`](../datv-dvbt2) ->
transport stream. With the `Auto` standard (the default) both demodulators search until one
locks.

The USB driver follows OnAir SDR's `core/src/source/hackrf_usb.cpp` (vendor requests,
eight 256 KiB bulk transfers in flight). GPL-3.0-or-later with OnAir's additional terms
([ADDITIONAL-TERMS.md](ADDITIONAL-TERMS.md)):

    Based on OnAir by Kristijonas Adomaitis - https://on-air.dev
    OnAir contributors: https://github.com/adswill/OnAir-SDR/blob/main/CONTRIBUTORS.md

## Radio setup for a 2 MHz channel

The HackRF runs at 4 x 8/7 x 2 = 9.142857 Msps, tuned 1.75 MHz above the channel so its DC
spike falls outside it; the baseband filter is 6 MHz. The front end mixes the channel down
and decimates by 4 to the native 2.2857 Msps. Other bandwidths (1 to 8 MHz) use the
smallest integer multiple that reaches 8 Msps. A 1.7 MHz DVB-T2 channel (native rate 131/71
Msps) runs the HackRF at 8 Msps; the front end decimates by 2 and resamples.

## Finding signals

`detect` finds DVB-T and DVB-T2 channels of 62.5 kHz to 8 MHz in a spectrum: centre, width, level and
the bandwidths that fit. `SignalFinder` does it from the radio samples, and with `near` finds channels of 12.5 to 50 kHz
on one frequency too. `HackRfDvbt::start_auto`
(module `auto`) finds the bandwidth of the signal on one frequency, decodes it and looks again when it
goes away. The module
documentation says how; [docs/CLI.md](../../docs/CLI.md) has the measured limits.

## Drivers

See [docs/USB-DRIVERS.md](../../docs/USB-DRIVERS.md). On Linux the kernel driver, if any, is
detached.

## Program

[`datv-hackrf-rx`](../../bins/datv-hackrf-rx) is the command-line receiver built on this library.

## Source

Imported as a snapshot from `cpicoto/HiDesReceiver`, branch `feature/rust-port`, commit
`2e8d929` (`rust/crates/datv-hackrf`). The program, which was `src/bin/datv-hackrf-rx.rs` there,
is now its own package.
