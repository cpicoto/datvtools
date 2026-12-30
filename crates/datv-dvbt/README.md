# datv-dvbt

DVB-T (EN 300 744) receiver: a Rust port of the DVB-T demodulator of
[OnAir SDR](https://github.com/adswill/OnAir-SDR) by Kristijonas Adomaitis
(`core/src/dvbt/`, `core/src/t2/t2ofdm.cpp`, `rust/onair_fec`), ported from the source of
December 17 2026 (commit 396143a).

    Based on OnAir by Kristijonas Adomaitis - https://on-air.dev
    OnAir contributors: https://github.com/adswill/OnAir-SDR/blob/main/CONTRIBUTORS.md

## Licence

GPL-3.0-or-later, with OnAir's additional terms under GPL section 7(b)
([ADDITIONAL-TERMS.md](ADDITIONAL-TERMS.md)): any program that contains this crate must show
the two lines above in its legal notices (`--version` / `--help` for a command-line program).
[OnAir-CONTRIBUTORS.md](OnAir-CONTRIBUTORS.md) is OnAir's contributor list as of the port.

## Source

Imported as a snapshot from `cpicoto/HiDesReceiver`, branch `feature/rust-port`, commit
`2e8d929` (`rust/crates/datv-dvbt`).

## What it does

samples at `bw * 8/7` MHz in, 188-byte transport packets out:

* acquisition of mode and guard interval by cyclic-prefix correlation, timing and fractional
  frequency loops, integer frequency offset and spectrum inversion from the continual pilots;
* a clock-correction resampler steered by the timing drift (radio clock error);
* TPS decoding (BCH, frame sync) that sets everything else up;
* channel estimation from the scattered pilots (time averaging, Kaiser interpolation over
  frequency, narrowed to the measured delay spread), equalisation, max-log soft demapping;
* symbol and bit de-interleaving, depuncturing, Viterbi (K=7), byte sync, Forney
  de-interleaving, Reed-Solomon (204,188), de-randomising;
* the low-priority stream of a hierarchical transmission on request.

`frontend::FrontEnd` takes the radio rate (an integer multiple of the native rate) with a
tuning offset to the native rate; `gen::Generator` is a modulator for the tests.

## Not ported (yet)

Early resync, window placement under strong echoes, time interpolation of the channel
estimate, CSI erasures, the channel locator, DVB-H in-depth interleaving and the
telemetry plots. A 2 MHz amateur channel with one transmitter does not need them; strong
multipath on a moving or very long path might.

## Tests

`cargo test -p datv-dvbt` (the crate is built optimised even in debug, see the workspace
`Cargo.toml`). `tests/loopback.rs` modulates and decodes 2K and 8K signals with noise,
frequency offset, clock error, spectrum inversion and the HackRF front end.
