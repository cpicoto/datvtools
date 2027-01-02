# Guidance for coding agents

For AI coding agents (Claude Code, Copilot, Codex and others) and for people who want the
short version. [CONTRIBUTING.md](CONTRIBUTING.md) has the full rules; this file is what to
know before changing anything.

## What this repository is

One command-line receiver per hardware type for Digital Amateur Television. Each program
tunes its hardware and writes an MPEG transport stream; none of them decodes or displays
video (one exception: analogue FM-ATV and AM-ATV, which have to be decoded and coded to make a stream). [docs/PLAN.md](docs/PLAN.md) explains the design, the phases and what is deliberately
out of scope. Read it before proposing structure.

```
crates/   libraries: demodulators, hardware drivers, protocols
bins/     one thin program per hardware type
apps/     the desktop application, a Cargo workspace of its own (its README has the checks)
docs/     plan, release process, driver setup
```

## Rules that are not negotiable

1. **Receive only.** Nothing here may key a transmitter.
2. **Licence and attribution.** The project is GPL-3.0-or-later. `datv-dvbt`, `datv-dvbt2`,
   `datv-hackrf` and every program that links them are ports of OnAir SDR and carry extra
   attribution terms under GPL section 7(b). Never remove or reword a copyright line, an SPDX
   line, `ADDITIONAL-TERMS.md`, `OnAir-CONTRIBUTORS.md` or the attribution text in
   `NOTICE.md`. Programs that link that code must print both OnAir lines in `--version` and
   `--help`; a test enforces it. If you are not sure whether a line is attribution, leave it.
3. **The command line and the JSON status are an interface.** Other programs start these
   tools and parse their output. Do not rename or remove a flag or a status field, or change
   what one means. Add; do not change.
4. **Demodulated bytes do not change by accident.** For the same input recording, the
   transport stream must be byte-identical before and after a change, unless the change is a
   deliberate, explained fix to the demodulator. The decode tests in
   `crates/datv-hackrf/tests/` check a fingerprint of the output for DVB-T and DVB-T2; update
   it only for such a fix.
5. **No `unsafe`.** It is denied workspace-wide.
6. **Nothing private in the repository.** No tokens, passwords, private hostnames or IP
   addresses, station configuration, callsign databases, or recordings that cannot be
   published. Tests generate their signals.
7. **No test needs a radio.** Say in the pull request what was and was not checked on real
   hardware. Do not claim hardware behaviour you could not test.

## Before you open a pull request

```
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo deny check advisories bans licenses sources
```

All four run in CI on Windows, Linux and macOS and must pass. The demodulators are slow
unoptimised, so they are built optimised even in test builds; expect the first build to take
a while.

## How work lands

- `main` is protected: changes arrive by pull request with CI green. Do not push to `main`
  and do not force-push shared branches.
- One topic per pull request. Link the issue it closes.
- User-visible changes get a line in [CHANGELOG.md](CHANGELOG.md).
- Releases are cut by the maintainer by tagging; see [docs/RELEASING.md](docs/RELEASING.md).
  Do not create tags or releases unless asked.
- New dependencies must pass `cargo deny` (licences compatible with GPL-3.0-or-later). Prefer
  pure-Rust crates: the programs ship as single files with nothing to install.
- Keep changes focused. No drive-by refactors of the imported demodulator code.

## Where the code came from

The first crates were imported as snapshots from the Rust port of HiDesReceiver; each crate's
README records the source commit. Fixes made here to imported code should also go back to that
repository until it depends on this one.
