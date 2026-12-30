# datvtools licence notice

datvtools is free software: you can redistribute it and/or modify it under the terms of the
GNU General Public License as published by the Free Software Foundation, either version 3 of
the License, or (at your option) any later version. See [LICENSE](LICENSE). It is distributed
WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A
PARTICULAR PURPOSE.

## Origin

The code is extracted from the Rust port of HiDesReceiver (`datvrepeater`,
`cpicoto/HiDesReceiver`, not a public repository, branch `feature/rust-port`, GPL-3.0-or-later,
cpicoto). Each import records the source commit.

## OnAir SDR

The DVB-T receiver and the HackRF USB driver are ports of code from OnAir SDR
(https://github.com/adswill/OnAir-SDR, GPL-3.0-or-later), Copyright (C) Kristijonas Adomaitis
and OnAir contributors.

    Based on OnAir by Kristijonas Adomaitis - https://on-air.dev
    OnAir contributors: https://github.com/adswill/OnAir-SDR/blob/main/CONTRIBUTORS.md

The DVB-T2 receiver is a port of the DVB-T2 code of the WW7ATS DVB-T firmware
(https://github.com/cpicoto/tezuka_fw, GPL-3.0-or-later, cpicoto) and of the T2 library it
uses, which comes from OnAir SDR with LDPC, BCH, bit interleaver and constellation tables from
gr-dvbt2 by Ron Economos (GPL-3.0); its L1 tables follow GNU Radio gr-dtv. The OnAir
attribution applies to it too.

OnAir adds attribution terms under section 7(b) of the GPL. They are reproduced next to the
code they cover (`ADDITIONAL-TERMS.md` in the crate) and apply to these programs and to
anything derived from them. Every program that links OnAir-derived code shows both attribution
lines above in `--version` and `--help`.

## librtlsdr

The RTL-SDR driver (`crates/datv-rtlsdr`, `device.rs` and `r82xx.rs`) is a Rust port of code from
librtlsdr 2.0.1 (https://osmocom.org/projects/rtl-sdr, GPL-2.0-or-later), used here under
GPL-3.0-or-later: Copyright (C) 2012-2014 Steve Markgraf, Copyright (C) 2012 Dimitri Stolnikov;
the tuner driver also Copyright (C) 2013 Mauro Carvalho Chehab, from the Linux kernel.

## Other components

Third-party crates from crates.io keep their own licences, checked by `cargo deny`. The release
packages carry their texts, and the notices of the Rust standard library, in
`third-party-licenses/`.
