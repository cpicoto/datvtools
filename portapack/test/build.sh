#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# build.sh <mayhem-firmware> <out>
M=$(realpath "$1")/firmware/common; cd "$(dirname "$0")/.."
g++ -std=c++20 -O2 -g -Wall -Wextra -fsanitize=undefined -DDAB_FFT_SIMD_PORTABLE -Icore -I$M -I$M/dab test/host.cpp core/*.cpp $M/dab/dab_ofdm.cpp $M/dab/dab_common.cpp -o "$2"
