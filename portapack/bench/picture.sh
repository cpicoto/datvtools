#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# picture.sh <in.ts>
T=$(realpath "$1"); cd "$(dirname "$0")/.."; d=$(mktemp -d)
arm-none-eabi-g++ -std=c++2a ${OPT:--Os -falign-functions=2} -mcpu=cortex-m4 -mthumb -mfloat-abi=hard -mfpu=fpv4-sp-d16 -fno-exceptions -fno-rtti -ffunction-sections -Wl,--gc-sections -DTS_FILE="\"$T\"" -Icore -nostartfiles --specs=nano.specs --specs=nosys.specs -T bench/link.ld bench/picture.cpp core/h264.cpp core/picture.cpp -o $d/a.elf || exit 1
timeout 100 qemu-system-arm -M mps2-an386 -icount shift=0 -semihosting -nographic -kernel $d/a.elf
arm-none-eabi-nm -S --size-sort -C $d/a.elf | grep -v ts_ | tail -${TOP:-14}; rm -r "$d"
