#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# h264.sh [work folder]: decodes generated streams and compares every I picture with FFmpeg's,
# sample for sample. Needs ffmpeg with libx264.
D=${1:-$(mktemp -d)}; mkdir -p "$D"; cd "$(dirname "$0")/.." || exit 1
g++ -std=c++20 -O2 -g -Wall -Wextra -fsanitize=undefined,address test/h264.cpp core/h264.cpp -o "$D/h264" || exit 1
fail=0
t() { # name size x264-params extra
    n=$1 s=$2 p=$3; shift 3
    ffmpeg -v error -y -f lavfi -i "testsrc2=size=$s:rate=10,noise=alls=12:allf=t" -frames:v 24 -pix_fmt yuv420p -c:v libx264 -x264-params "$p" "$@" "$D/$n.h264" || { fail=1; return; }
    ffmpeg -v error -y -skip_loop_filter all -skip_frame nokey -i "$D/$n.h264" -f rawvideo "$D/$n.ref"
    printf '%-10s ' "$n"; "$D/h264" "$D/$n.h264" "$D/$n.yuv" | tr '\n' ' '
    if [ -s "$D/$n.ref" ] && cmp -s "$D/$n.ref" "$D/$n.yuv"; then echo same; else echo DIFFERENT; fail=1; fi
}
t cavlc 320x240 keyint=6:cabac=0:8x8dct=0:bitrate=300 -profile:v baseline
t cabac 352x288 keyint=6:cabac=1:8x8dct=0:bitrate=300 -profile:v main
t high 720x576 keyint=6:cabac=1:8x8dct=1:bitrate=600
t high-vlc 640x360 keyint=6:cabac=0:8x8dct=1:bitrate=600
t matrices 640x360 keyint=6:cqm=jvt:cabac=1:8x8dct=1:qp=18
t mat-vlc 640x360 keyint=6:cqm=jvt:cabac=0:8x8dct=1:qp=30
t slices 640x480 keyint=6:slices=4:bitrate=400
t parts 640x480 keyint=6:slice-max-mbs=17:bitrate=400
t fine 320x180 keyint=6:qp=2:cabac=1
t fine-vlc 320x180 keyint=6:qp=2:cabac=0
t coarse 1280x720 keyint=6:qp=44
t offsets 640x360 keyint=6:qp=33:chroma-qp-offset=7
t pcm 176x144 keyint=3:qp=1 -vf format=yuv420p,noise=alls=100:allf=t -profile:v high
t pcm-vlc 176x144 keyint=3:qp=1:cabac=0 -vf format=yuv420p,noise=alls=100:allf=t
t big 1920x1080 keyint=12:bitrate=2000
rm -f "$D"/*.yuv "$D"/*.ref
exit $fail
