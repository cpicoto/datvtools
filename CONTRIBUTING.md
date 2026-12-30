# Contributing to datvtools

## Build and test

The toolchain is pinned in `rust-toolchain.toml`; `rustup` installs it on first use. CI runs
these on Windows, Linux and macOS, and all of them must pass:

```
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo deny check advisories bans licenses sources
```

The last one needs [cargo-deny](https://github.com/EmbarkStudios/cargo-deny). `Cargo.lock` is
committed; when you change dependencies, commit the updated lock file too.

The demodulator crates are built optimised even in debug and test builds, because they are too
slow otherwise. If you add a signal-processing crate, give it a `[profile.dev.package.<name>]`
entry in the root `Cargo.toml`.

No test may need radio hardware.

## Code rules

- Each crate takes its version, licence, repository and lints from the workspace
  (`version.workspace = true`, `[lints] workspace = true`, and so on).
- `unsafe` code is denied in the whole workspace.
- These programs only receive. Nothing here may key a transmitter.

## Licence headers

datvtools is GPL-3.0-or-later, and contributions are accepted under the same licence. Every new
source file starts with an SPDX line and a copyright line:

```rust
// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) <year> <holder>
```

When you change an existing file, keep every copyright, SPDX and attribution line in it as it
is. You may add a line for yourself.

Some crates are ports of [OnAir SDR](https://github.com/adswill/OnAir-SDR), which adds
attribution terms under section 7(b) of the GPL. For those:

- Never remove or reword `ADDITIONAL-TERMS.md`, `OnAir-CONTRIBUTORS.md` or the attribution lines.
- A program that links OnAir-derived code must show both attribution lines from
  [NOTICE.md](NOTICE.md) in `--version` and in `--help`.
- If you port code from another project, name the project, its licence and the source commit in
  the crate's README and in `NOTICE.md`.

## Do not commit

Tokens, passwords, private hostnames or IP addresses, station configuration, callsign databases,
or recordings you may not publish. If a test needs a signal, generate it in the test where
possible.

## Pull requests

`main` is protected: every change arrives by pull request, and the three CI jobs (Windows,
Linux, macOS) must pass before it can merge.

- Keep each pull request to a single topic and link the issue it closes.
- Say which systems you tested on and whether real hardware was involved. If you could not
  test with a radio, say so.
- Do not rename or remove a command-line flag or a JSON status field, or change what one
  means: other programs start these tools and parse their output.
- Add a line to [CHANGELOG.md](CHANGELOG.md) when users will notice the change.

## Releases

The maintainer cuts releases by tagging; see [docs/RELEASING.md](docs/RELEASING.md).

## Other guidance

- [AGENTS.md](AGENTS.md): the short version of these rules, for coding agents and people.
- [docs/PLAN.md](docs/PLAN.md): the design and what is planned.
- [SECURITY.md](SECURITY.md): how to report a security problem.
- [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).
