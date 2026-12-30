# datv-pluto

Pluto+ and ADALM-Pluto receiver for datvtools: a pure-Rust client for the radio's I/Q daemon (`iiod`,
TCP 30431; no libiio) as the input of the receive chain of [`datv-hackrf`](../datv-hackrf), with its
demodulators and its search for signals.

- `iiod`: the text protocol of the daemon, and its description of the radio.
- `device`: setting the receiver up, the samples, and what goes wrong meanwhile.
- `receiver`: settings, status, and the receiver itself.

## Radio setup

- **Rate.** Every sample crosses the network as 4 bytes, so the radio runs at the first multiple of the
  channel's own rate from 4.55 Msps up: 4.57 Msps (146 Mbit/s) up to 2 MHz, 6.86 Msps (219 Mbit/s) for
  6 MHz, 9.14 Msps (293 Mbit/s) for 8 MHz. `--auto` scans at 13.71 Msps (439 Mbit/s), where lost samples
  do no harm. Analogue television needs more than its picture: 13.71 Msps for FM-ATV up to 12 MHz wide, 20 Msps
  (640 Mbit/s) for a wider one, 9.14 Msps for AM-ATV.
- **Tuning.** To the middle of the channel: the transceiver takes its own DC offset out. For AM-ATV 2.9 MHz
  above the picture carrier, so that picture and sound fit.
- **Gain.** The transceiver's `slow_attack` control, or a fixed one.
- **Lost samples.** The converter's status register says when the network did not take the samples in
  time.

## The transmitter

Receive only: no setting of the transmitter is written. It shares the sample rate with the receiver,
though, so:

- On the WW7ATS DVB-T firmware, a radio that is on the air is refused when receiving needs another
  rate. Other firmware leaves the transmitter's oscillator on all the time, so this cannot be told there.
- At the end the radio gets back the settings it had, unless another program has changed the rate since.
  A receiver that is killed cannot do that.
- A rate changed by another program ends the reception with an error.

## Licence

The receive chain it links makes the whole GPL-3.0-or-later with OnAir's additional terms
([ADDITIONAL-TERMS.md](ADDITIONAL-TERMS.md)):

    Based on OnAir by Kristijonas Adomaitis - https://on-air.dev
    OnAir contributors: https://github.com/adswill/OnAir-SDR/blob/main/CONTRIBUTORS.md
