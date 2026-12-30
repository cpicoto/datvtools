#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# matrix.sh <gen> <host>: guard mod rate snr offset ppm symbols
run() {
    d=$(mktemp -d) || return 1
    "$GEN" $1 $2 $3 $4 $5 $6 $7 $d/a.s16 $d/a.ts && printf '%-26s ' "$*" && "$HOST" $d/a.s16 $d/a.ts
    r=$?
    rm -r "$d"
    return $r
}
export GEN=$1 HOST=$2
[ -n "$3" ] && { shift 2; run "$@"; exit; }
xargs -P 3 -I{} sh -c '"$0" "$GEN" "$HOST" {}' "$0" <<L
0 0 0 6 0 0 600
1 0 0 6 -7.4 20 600
2 0 0 5 12.5 -20 600
3 0 0 4 30.2 10 600
0 0 1 7 1 0 600
0 0 2 8 -2.1 0 600
0 0 3 9 0.5 0 600
0 0 4 10 0.5 0 600
3 1 0 12 0.4 0 600
0 1 1 14 5.6 10 600
1 1 2 16 -5.4 -10 600
2 1 4 18 3 0 600
3 2 0 18 0.1 0 600
0 2 1 20 -0.1 10 600
0 2 2 22 2.2 0 600
1 2 3 24 2.2 0 600
0 2 4 26 0.45 5 600
L
