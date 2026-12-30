#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# run.sh <mayhem-firmware> <gen> guard mod rate snr
M=$(realpath "$1")/firmware/common; G=$(realpath "$2"); shift 2; cd "$(dirname "$0")/.."; d=$(mktemp -d)
"$G" $1 $2 $3 $4 0.3 1 ${SYMBOLS:-230} $d/a.s16 $d/a.ts
python3 -c "import sys,array;a=array.array('h',open(sys.argv[1],'rb').read());open(sys.argv[2],'wb').write(array.array('b',a).tobytes())" $d/a.s16 $d/a.s8
arm-none-eabi-g++ -std=c++2a ${OPT:--Os -falign-functions=2} -mcpu=cortex-m4 -mthumb -mfloat-abi=hard -mfpu=fpv4-sp-d16 -fno-exceptions -fno-rtti -fno-math-errno -ffunction-sections -Wl,--gc-sections -DPRALINE -include bench/lap.hpp -DIQ_FILE="\"$d/a.s8\"" -Icore -I$M -I$M/dab -nostartfiles --specs=nano.specs --specs=nosys.specs -T bench/link.ld bench/m4.cpp core/*.cpp $M/dab/dab_ofdm.cpp $M/dab/dab_common.cpp -o $d/a.elf 2>$d/log || { cat $d/log; exit 1; }
echo "guard $1 mod $2 rate $3"; timeout 100 qemu-system-arm -M mps2-an386 -icount shift=0 -semihosting -nographic -kernel $d/a.elf
arm-none-eabi-nm -S --size-sort $d/a.elf | tail -8; cp $d/a.elf /tmp/m4.elf; rm -r "$d"
