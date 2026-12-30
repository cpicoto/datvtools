# datv-pluto-rx

Receives DVB-T, DVB-T2 or analogue FM-ATV or AM-ATV with a Pluto+ or ADALM-Pluto, whose I/Q samples it reads over the network, or
decodes an IQ recording, and writes the transport stream to a file or sends it over UDP.

```
datv-pluto-rx --list                                      # is the radio at plutoplus.local?
datv-pluto-rx --freq 435.25 --bw 2 --udp 127.0.0.1:5600   # TS to OBS / VLC
datv-pluto-rx --host 192.168.2.1 --freq 1265 --auto       # find the bandwidth and standard
datv-pluto-rx --freq 1255 --bw 6 --gain 40 --input 2      # fixed gain, second receiver input
datv-pluto-rx --freq 1255 --standard fm --bw 17           # analogue FM-ATV with its sound at 6.5 MHz
datv-pluto-rx --freq 439.25 --standard am                 # analogue AM-ATV, on its picture carrier
datv-pluto-rx --bw 2 --record cap.cs8 --seconds 20        # also keep the samples
datv-pluto-rx --bw 2 --iq-file cap.cs8 --ts-out cap.ts    # decode a recording: the same --bw
```

What differs from [`datv-hackrf-rx`](../datv-hackrf-rx):

| | `datv-pluto-rx` | `datv-hackrf-rx` |
| --- | --- | --- |
| Which radio | `--host` name or address, `plutoplus.local` by default | `--serial` |
| Frequency | 70 to 6000 MHz, as far as the radio's firmware allows | 1 MHz to 6 GHz |
| Gain | `--gain` in dB; left out, the radio sets it | `--lna`, `--vga`, `--amp` |
| Receiver input | `--input` 1 or 2 | one |
| `--offset-khz` | 0: the radio takes its DC offset out | 1750 |
| Recordings | 4.57 to 9.14 Msps, as `--bw` gives | 9.14 Msps, or as `--bw` gives |
| FM-ATV | 12 MHz wide; the sound at 6.0 and 6.5 MHz needs `--bw 17` and a network for 640 Mbit/s | 17 MHz wide |
| No radio | exit code 3 | exit code 1 |

The flags are described in [docs/CLI.md](../../docs/CLI.md), the JSON status in
[docs/STATUS.md](../../docs/STATUS.md), how the radio is set up in
[`datv-pluto`](../../crates/datv-pluto).

## Setting the radio up

The radio must be on the network and run its I/Q daemon (`iiod`, TCP port 30431). Stock firmware does.
The **WW7ATS DVB-T firmware** keeps it off; to turn it on, log in to the radio and create the switch
file, then restart it:

```
touch /boot/dvbt/net_sdr     # when it boots from flash: touch /mnt/jffs2/net_sdr
reboot
```

While it is on, every device on the network can control the radio, its transmitter included, without a
login. Delete the file and restart to turn it off again.

Use a cable, not Wi-Fi: a 2 MHz channel takes 146 Mbit/s and an 8 MHz one 293 Mbit/s;
AM-ATV takes 293 Mbit/s and FM-ATV 439. `drops` in the
status counts samples lost on the way.

The transmitter is never touched, but it shares the radio's sample rate. Do not transmit with the radio
while it receives; if its transmitter changes the rate, the reception ends with an error.

## Licence

GPL-3.0-or-later with OnAir's additional terms ([ADDITIONAL-TERMS.md](ADDITIONAL-TERMS.md)):

    Based on OnAir by Kristijonas Adomaitis - https://on-air.dev
    OnAir contributors: https://github.com/adswill/OnAir-SDR/blob/main/CONTRIBUTORS.md
