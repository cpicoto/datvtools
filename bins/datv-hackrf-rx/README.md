# datv-hackrf-rx

Receives DVB-T, DVB-T2 or analogue FM-ATV or AM-ATV with a HackRF One, or decodes an IQ recording, and
writes the transport stream to a file or sends it over UDP.

```
datv-hackrf-rx --list
datv-hackrf-rx --freq 435.25 --bw 2 --lna 32 --vga 24 --seconds 30
datv-hackrf-rx --record cap.cs8 --seconds 20          # also keep the raw samples
datv-hackrf-rx --iq-file cap.cs8 --ts-out cap.ts      # decode a recording
datv-hackrf-rx --udp 127.0.0.1:5600                   # TS to OBS / VLC
datv-hackrf-rx --bw 1.7 --standard t2                 # DVB-T2 only, 1.7 MHz channel
datv-hackrf-rx --freq 1265 --auto                     # find the bandwidth and standard
datv-hackrf-rx --freq 1255 --standard fm --udp 127.0.0.1:5600   # analogue FM-ATV (Icom IC-905)
datv-hackrf-rx --freq 439.25 --standard am --udp 127.0.0.1:5600 # analogue AM-ATV, on its picture carrier
datv-hackrf-rx --freq 437.75 --auto --json --view-from 435.5 --view-to 440  # only this in the spectrum
```

`--standard fm` receives the ATV mode of the Icom IC-905: NTSC or PAL on FM, with sound on a
subcarrier; `--standard am` receives the same on AM. The program makes the transport stream itself (MPEG-2 video at 720 x 480 or 720 x 576, MP2 sound).
Details and limits: [docs/CLI.md](../../docs/CLI.md) ("Analogue FM-ATV and AM-ATV") and
[`datv-atv`](../../crates/datv-atv).

`--auto` stays on `--freq` and needs neither the bandwidth nor the standard, analogue ones included; what it finds, and how it
goes with the other flags, is in [docs/CLI.md](../../docs/CLI.md) ("Finding the bandwidth").

USB driver setup: [docs/USB-DRIVERS.md](../../docs/USB-DRIVERS.md). The radio setup and the
receive chain are described in [`datv-hackrf`](../../crates/datv-hackrf).

## Source

Imported as a snapshot from `cpicoto/HiDesReceiver`, branch `feature/rust-port`, commit
`2e8d929` (`rust/crates/datv-hackrf/src/bin/datv-hackrf-rx.rs`).

## Licence

GPL-3.0-or-later with OnAir's additional terms ([ADDITIONAL-TERMS.md](ADDITIONAL-TERMS.md)):

    Based on OnAir by Kristijonas Adomaitis - https://on-air.dev
    OnAir contributors: https://github.com/adswill/OnAir-SDR/blob/main/CONTRIBUTORS.md
