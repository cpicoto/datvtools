# datv-atv

Analogue amateur television on FM, as the Icom IC-905 sends it, and on AM: I/Q samples in, an MPEG
transport stream with standard-definition video and sound out. Used by
[`datv-hackrf-rx`](../../bins/datv-hackrf-rx), [`datv-pluto-rx`](../../bins/datv-pluto-rx) and
[`datv-rtlsdr-rx`](../../bins/datv-rtlsdr-rx) (`--standard fm`, `--standard am`, `--auto`).

```
I/Q -> 20 Msps, channel filter -> FM or AM demodulator -+-> sync, NTSC / PAL -> MPEG-2 video -+-> TS
                                                        +-> sound subcarrier -> MP2 audio ----+
```

There is no transport stream on the air in this mode, so this is the one receiver here that has to
decode a picture and code it again. It is all Rust, with nothing to install.

- **Line standard, polarity, deviation:** measured from the sync pulses. NTSC (525 lines) and PAL
  (625 lines), colour or not. SECAM and PAL with 525 lines come out without the right colours.
- **FM near the noise:** a wide channel filter takes turns with one of 10 MHz until there is a picture.
- **AM:** locks to the picture carrier, up to 100 kHz off. The part of the spectrum that has both sidebands
  is halved, so one cut sideband and two whole ones give the same picture. Negative or positive
  modulation.
- **Recognizing it** (`detect`): 12 ms of samples are demodulated as FM and as AM and folded at the line
  rates of the two systems. A flat pulse as long as a sync pulse that stays in place is the sign.
- **Rate:** any; the samples are brought to 20 Msps. What the radio left out stays out: from an RTL-SDR
  (2.4 Msps) an AM picture is coarse, without colour and sound.
- **Picture:** 720 x 480 or 720 x 576, interlaced as received, 4:3. The colour is separated with a
  three-line comb. The picture reaches up to 0.55 MHz below the sound subcarrier, and to 5.3 MHz
  at most.
- **Sound:** 6.5, 6.0 or 4.5 MHz (on AM 5.5 too), found by itself, or any other from 4 to 8 MHz. One channel. A
  deviation of 50 kHz (25 kHz at 4.5 MHz) gives half of full scale. De-emphasis 50 us (75 us at
  4.5 MHz). Without a subcarrier the stream has a silent sound channel.
- **Video pre-emphasis** (CCIR 405) is not undone. The IC-905 is reported to use none; a picture from
  a transmitter that does has too much contrast in its detail.
- **Stream:** MPEG-2 video of I pictures only, so a player can start at any picture; MPEG-1 Layer II
  audio at 128 kbit/s. Constant bit rate, clocked by the radio's samples.

`gen` makes test signals in memory, as the DVB crates do for theirs. Nothing here transmits.

## What is known of the IC-905

- ATV on the 1200 MHz band and up, analogue FM. Receive filters of 17, 10 and 5 MHz. Sound subcarrier
  off, 4.5, 6.0 or 6.5 MHz; 6.5 as delivered (Icom's manuals).
- Users report little or no video pre-emphasis and a low video level
  ([BATC forum](https://forum.batc.org.uk/viewtopic.php?p=36882)).
- Its video and sound deviation were not found in a published source. The video does not depend on
  them; the loudness of the sound does. The status shows what is measured.
