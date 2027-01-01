# datv-dvbt2

DVB-T2 (ETSI EN 302 755) receiver for datvtools, for the signals the WW7ATS DVB-T2 firmware
sends: 2K FFT, SISO, one PLP carrying a transport stream, 16200-bit FEC frames, T2-Base or
T2-Lite, QPSK to 256-QAM (rotated or not), every code rate, the four 2K guard intervals and their
pilot patterns, with or without time interleaving, 1 to 8 MHz channels
and the narrow channels of 62.5, 125, 250, 333, 500 and 667 kHz.

## Where it comes from

* Coding and framing: a port of the DVB-T2 code of tezuka_fw (cpicoto, branch
  `feat/plutoskyr2-dvbt`, tag `v0.3.24-dvbt.11`): `app/dvbt/src/dvbt2_frame.h` (L1, frame,
  frequency interleaver, pilots, P1), `dvbt2_tx.cpp` (BB frames) and `dvbt2_rx.cpp` (L1 decoding,
  back end), and of the T2 library they use (`app/zynqrx/src/t2fec.cpp`, from OnAir's
  `core/src/t2/t2fec.cpp`; tables from gr-dvbt2 by Ron Economos). `src/tables.rs` is generated
  from those two files.
* Receive front end: tezuka_fw has it in the FPGA (P1, synchronisation, FFT, channel estimate).
  Here it is in software, following the same steps.

All of it is GPL-3.0-or-later; the parts from OnAir carry its attribution terms
([ADDITIONAL-TERMS.md](ADDITIONAL-TERMS.md)).

## Source

Imported as a snapshot from `cpicoto/HiDesReceiver`, branch `feature/rust-port`, commit
`2e8d929` (`rust/crates/datv-dvbt2`).

## What it does

samples at the native rate in (`64/7 x bw/8` Msps, 131/71 Msps at 1.7 MHz), 188-byte packets out:

* P1 detection from the C-A-B structure (correlations at 542 and 482 samples with the
  one-carrier shift) gives the start of every frame;
* guard interval and fractional carrier offset from the cyclic prefix of the P2 symbols, whole
  carriers of offset (searched over +-64, up to the guard band of 171 in a narrow channel) from the P2 pilots;
* the channel from the P2 pilots, averaged over the 8 P2 symbols; per data symbol the common
  phase and the timing slope from the scattered and continual pilots, and the FFT window moved
  when the timing drifts (radio clock error);
* L1-pre and L1-post from every frame (the mode is followed when it changes);
* frequency, cell and time de-interleaving, soft demapping with the per-carrier noise, layered
  sum-product LDPC over the 360-bit structure (blocks shared out over up to 4 threads), BCH,
  BB frames back to packets with their CRC-8 checked.

`frontend::T2FrontEnd` brings any radio rate to the native rate (mixer, half-rate stages,
polyphase resampler); `gen::Generator` is a modulator for the tests.

## How it was checked

* The generator was compared with tezuka_fw's own transmitter (`dvbt2_tx.cpp` built on a PC):
  the carriers of every symbol and the P1 agree to float rounding in 10 configurations
  (all constellations, rates 1/2 to 5/6 and the T2-Lite 1/3 and 2/5, rotation, time
  interleaving, all four guard intervals, the four L1-post constellations). That transmitter
  was in turn checked against GNU Radio gr-dtv and a commercial DVB-T2 tuner.
* The tests decode the generator's signal with carrier offsets up to 40 carriers, 30 ppm of
  clock error, echoes and noise near the threshold, and through the HackRF chain at 1.7 and
  2 MHz (`crates/datv-hackrf/tests/file_source_t2.rs`).
* Speed (4 cores, 2 MHz, `cargo test --release -p datv-dvbt2 speed -- --ignored --nocapture`):
  about 8 times real time at QPSK to 256-QAM, 6 times near the threshold.

## Not handled

FFT sizes other than 2K, MISO, several PLPs, 64800-bit frames, high efficiency mode, FEF,
PAPR reduction, TFS. L1 says so (the status shows the reason) and nothing is decoded.
