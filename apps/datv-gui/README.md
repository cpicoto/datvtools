# datvtools desktop application

Starts the datvtools receivers, shows what they report, and stops them. It is a front end for the
command-line programs: it does not receive anything itself. [docs/GUI-PLAN.md](../../docs/GUI-PLAN.md)
has the design and what comes next.

**Status: new.** It is in the Windows packages, as `datv-gui.exe`; elsewhere it has to be built. There are two windows so far:

- **Receivers:** the receivers found, the radios each one sees, and those started, with lock, SNR
  and bit rate. Options are typed as on the command line for now
  ([docs/CLI.md](../../docs/CLI.md)). Closing this window stops the receivers and quits.
- **Log:** a receiver's messages and the exact command line it was started with. One window per
  receiver; closing it does not stop the receiver.

To watch the picture, give the receiver `--udp 127.0.0.1:5600` and open `udp://127.0.0.1:5600` in
mpv or VLC.

It looks for receivers in the folder chosen with "Choose folder…", then beside itself, then on the
`PATH`. A receiver is any program named `datv-<hardware>-rx` that answers `--describe`; the
application knows nothing about particular hardware. It asks each one it finds for its description and
its radios (`--list`) when it starts. `datv-sdr-rx` does not describe itself yet, so it is shown but
cannot be started.

## Build and run

Needs the Rust toolchain, Node.js 22 or later, and Tauri's
[system packages](https://v2.tauri.app/start/prerequisites/) (Ubuntu: `libwebkit2gtk-4.1-dev`,
`librsvg2-dev`).

```
cargo build -p datv-fake-rx                  # in the repository's root
cd apps/datv-gui
npm ci
DATVTOOLS_DIR=$PWD/../../target/debug npm run tauri dev
```

`DATVTOOLS_DIR` is a folder that is looked in first; give an absolute path. In PowerShell set it
with `$env:DATVTOOLS_DIR = "C:\path\to\datvtools"`.
`npm run tauri build -- --no-bundle` makes a program without an installer, in
`src-tauri/target/release`.

## Where things are

| | |
| --- | --- |
| `src/` | The windows: React and TypeScript. `npm test` runs them against a stand-in for the back end. |
| `src-tauri/` | The back end: commands for the windows, settings. A Cargo workspace of its own, because it needs WebKitGTK on Linux. |
| `../../crates/datv-supervisor` | Finding, starting, watching and stopping receivers. In the main workspace, tested with `datv-fake-rx`. |
| `e2e/run.py` | Uses the built application with the fake receiver, on Linux and Windows. |
