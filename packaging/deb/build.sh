#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Builds datvtools_<version>_<arch>.deb from programs already built for one Linux target.
#
#   packaging/deb/build.sh <version> <target> <program>...
#
# Run from the repository root after `cargo build --release --target <target>` and
# `packaging/licenses/collect.py third-party-licenses <program>...`. Prints the file name of
# the package. See docs/RELEASING.md.
set -eu

version=$1 target=$2
shift 2
case "$target" in
    x86_64-unknown-linux-gnu) arch=amd64 ;;
    aarch64-unknown-linux-gnu) arch=arm64 ;;
    *) echo "no Debian architecture for $target" >&2; exit 1 ;;
esac
# Debian sorts "~" before the release: 0.2.0~rc1 comes before 0.2.0, as 0.2.0-rc1 does in Cargo.
debversion=$(printf '%s' "$version" | tr '-' '~')
deb="datvtools_${debversion}_${arch}.deb"
root=$(mktemp -d)
chmod 755 "$root"
trap 'rm -rf "$root"' EXIT

mkdir -p "$root/DEBIAN" "$root/usr/bin" "$root/usr/share/doc/datvtools" "$root/usr/lib/udev/rules.d"
glibc=0
for bin in "$@"; do
    install -m 755 "target/$target/release/$bin" "$root/usr/bin/$bin"
    # the newest glibc symbol version any program needs is the package's minimum glibc
    need=$(objdump -T "$root/usr/bin/$bin" | sed -n 's/.*GLIBC_\([0-9.]*\).*/\1/p' | sort -V | tail -n 1)
    glibc=$(printf '%s\n%s\n' "$glibc" "$need" | sort -V | tail -n 1)
done

# GPL section 7(b): the additional terms and the notices travel with the binaries.
doc="$root/usr/share/doc/datvtools"
install -m 644 LICENSE "$doc/copyright"
install -m 644 NOTICE.md README.md CHANGELOG.md "$doc/"
install -m 644 crates/datv-dvbt/ADDITIONAL-TERMS.md crates/datv-dvbt/OnAir-CONTRIBUTORS.md "$doc/"
install -m 644 crates/datv-codec2/LICENSE-LGPL-2.1 "$doc/"
install -m 644 docs/USB-DRIVERS.md docs/RENDERERS.md "$doc/"
mkdir "$doc/third-party-licenses"
install -m 644 third-party-licenses/crates.txt third-party-licenses/rust-standard-library.html \
    "$doc/third-party-licenses/"

install -m 644 packaging/deb/60-datvtools-hackrf.rules packaging/deb/60-datvtools-rtlsdr.rules \
    "$root/usr/lib/udev/rules.d/"
install -m 755 packaging/deb/postinst packaging/deb/postrm "$root/DEBIAN/"

size=$(du -sk --exclude=DEBIAN "$root" | cut -f1)
cat > "$root/DEBIAN/control" <<CONTROL
Package: datvtools
Version: $debversion
Architecture: $arch
Maintainer: datvtools <https://github.com/cpicoto/datvtools>
Installed-Size: $size
Depends: libc6 (>= $glibc)
Section: hamradio
Priority: optional
Homepage: https://github.com/cpicoto/datvtools
Description: Digital Amateur Television receivers
 One command-line receiver per hardware type. Each program tunes its hardware
 and writes an MPEG transport stream to UDP or a file. Receive only.
 .
 Programs: $*.
 .
 The DVB-T and DVB-T2 receivers and the HackRF driver are based on OnAir by
 Kristijonas Adomaitis (https://on-air.dev), the RTL-SDR driver on librtlsdr;
 see /usr/share/doc/datvtools.
CONTROL

dpkg-deb --root-owner-group --build "$root" "$deb" >/dev/null
echo "$deb"
