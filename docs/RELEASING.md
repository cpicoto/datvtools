# Releasing

A release is a Git tag. The `release` workflow does the rest: it builds every program for
Windows (x64, ARM64), Linux (x64, ARM64) and macOS (Apple silicon, Intel), packages each with
the licence files, and publishes a GitHub release with checksums.

## Steps

1. Choose the version. All crates share one version, in `[workspace.package]` of the root
   `Cargo.toml`.
2. In a pull request: set that version, run `cargo check` so `Cargo.lock` follows,
   `cargo update -p datv-supervisor` in `apps/datv-gui/src-tauri` for the lock file there, and add a
   `## <version>` section at the top of `CHANGELOG.md`. That section becomes the release
   notes, so write it for users: what changed, and what was and was not tested with real
   hardware.
3. Merge the pull request once CI is green.
4. Tag the merge commit and push the tag:

   ```
   git switch main && git pull
   git tag -a v0.1.0 -m "datvtools 0.1.0"
   git push origin v0.1.0
   ```

5. Watch the `release` run. It fails, publishing nothing, if the tag does not match the
   version in `Cargo.toml` or if `CHANGELOG.md` has no section for it.

Never move or reuse a published tag. If a release is wrong, fix it and release the next patch
version.

## Trying the build without releasing

Run the `release` workflow by hand from the Actions tab (Run workflow). It builds and packages
everything and keeps the packages as workflow artifacts for a week; nothing is published. A
pull request that changes `.github/workflows/release.yml` does the same automatically.

## What is in a package

`datvtools-<version>-<target>.zip` (Windows) or `.tar.gz`: the programs, `LICENSE`,
`NOTICE.md`, `ADDITIONAL-TERMS.md`, `OnAir-CONTRIBUTORS.md`, `LICENSE-LGPL-2.1`, `README.md`, `CHANGELOG.md`,
`docs/USB-DRIVERS.md`, `docs/RENDERERS.md` and `third-party-licenses/`. The licence files must
stay in the package: the OnAir attribution terms require them to travel with the binaries, and
so do the licences of the third-party crates.

`third-party-licenses/` holds the licence texts of the crates.io crates in the programs
(`crates.txt`) and the Rust project's notices for its standard library
(`rust-standard-library.html`). `packaging/licenses/collect.py` makes both from `Cargo.lock` and
the toolchain. The Windows packages also have `gui.txt`, the same for the desktop application. It stops if a crate has no licence text; CI runs it on every pull request, so that
shows before a release.

The Windows packages also hold the desktop application, `datv-gui.exe`. It finds the receivers in its
own folder, and needs Microsoft's WebView2 runtime, which Windows 11 has. It is not in the Linux and macOS
packages yet.

For Linux there is also a Debian package, `datvtools_<version>_amd64.deb` and
`datvtools_<version>_arm64.deb`, built by `packaging/deb/build.sh`. One `datvtools` package
holds every program. It installs:

- the programs in `/usr/bin`;
- the licence files in `/usr/share/doc/datvtools/` (`LICENSE` as `copyright`, `NOTICE.md`,
  `ADDITIONAL-TERMS.md`, `OnAir-CONTRIBUTORS.md`, `LICENSE-LGPL-2.1`, `README.md`, `CHANGELOG.md`,
  `USB-DRIVERS.md`, `RENDERERS.md`, `third-party-licenses/`);
- a udev rule, `/usr/lib/udev/rules.d/60-datvtools-hackrf.rules`, so a normal user can open
  a HackRF (`1d50:6089`, and the Jawbreaker and rad1o ids) without root. It gives the user at
  the machine access (`uaccess`) and the `plugdev` group, the same as the rule of the `hackrf`
  package; the two have different file names and can both be installed. The post-install
  script reloads udev where it runs. `60-datvtools-rtlsdr.rules` does the same for an RTL-SDR
  (`0bda:2838` and `0bda:2832`).

It is built on Ubuntu 22.04, like the `.tar.gz` packages, and needs glibc 2.35 or newer (the
`Depends: libc6` line is computed from the programs at build time). Install it with
`sudo apt install ./datvtools_<version>_amd64.deb`. Every release run, a pull request that
changes `packaging/` included, installs the package in a clean Ubuntu 22.04 container, runs
`--version`, and purges it again. There is no APT repository: download the package from the
release page.

`SHA256SUMS.txt` lists the SHA-256 of every package, the Debian packages included.

The programs are not code-signed. Windows SmartScreen and macOS Gatekeeper will warn about
them; on macOS, `xattr -d com.apple.quarantine <program>` clears the warning for a downloaded
file.

## Adding a program to the release

Add its package name to `BINS` at the top of `.github/workflows/release.yml`.

## Before a release goes public

Run the hardware checks in [TESTING.md](TESTING.md) by hand and put the result in the
changelog section. No automated
test uses a radio.
