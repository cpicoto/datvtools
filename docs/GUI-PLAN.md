# GUI plan

A desktop application that starts the datvtools receivers, controls their parameters and
shows what they report in separate windows, starting with a spectrum analyzer of what the
receiver is hearing. Built with Tauri, for Windows, Linux and macOS.

Written 2026-12-19. Built so far: G0, except for `datv-sdr-rx`, and G1, in
[apps/datv-gui](../apps/datv-gui) and `crates/datv-supervisor`; of G4, the program in the Windows packages,
without an installer. This plan sits on top of
[PLAN.md](PLAN.md); read that first.

## What the GUI is, and is not

It is a front end for the command-line tools. It does not demodulate, talk to hardware or
decode video itself: it starts a receiver as a child process, passes it parameters, reads its
status, and draws. Everything the GUI can do, a script can do with the same tool.

That keeps one implementation of each receiver, lets the tools stay useful on their own, and
means a GUI crash or a tool crash does not take the other down.

It is generic. The GUI has no built-in knowledge of the HackRF or of any other hardware. Each
tool describes itself, and the GUI builds its controls from that description. A new receiver
then appears in the GUI without GUI changes.

## What exists to build on

Checked in the code on `main`:

- `datv-hackrf-rx --json` prints one JSON object per status interval (`--status-ms`). It
  carries lock state, standard, TPS, SNR, carrier offset, clock error, TS bitrate, packet
  counts, input level, clipping, dropped transfers, the gains in use, and a **spectrum**: bin
  powers in dBFS, lowest frequency first, with the centre, the span, and the received
  channel's centre and width for a marker.
- `--stdin-watch` stops the receiver when its standard input closes, so it dies with its
  parent even if the parent is killed.
- `--list` reports the connected radios.
- The C# HiDesReceiver application already drives `datv-hackrf-rx` this way and draws a
  spectrum window from it, so the approach is proven.

Not there yet, and needed:

- **Parameters cannot change while a receiver runs.** Changing the frequency or a gain today
  means stopping and restarting the tool.
- **Only one tool emits a spectrum.** `datv-sdr-rx` (not yet imported) reads a transport
  stream a board already demodulated and has no samples to analyse.
- **There is no constellation in the status.** A constellation window needs the demodulator
  to export points.
- **The status format is not a written contract yet.**

## Architecture

```
+-------------------------- datvtools GUI (Tauri) ---------------------------+
|  web front end (TypeScript)             Rust back end                      |
|  windows: receivers, spectrum,   <-->   process supervisor: start, stop,    |
|  signal, log, ...                       restart, one per running receiver  |
|                                         reads status lines, fans them out  |
+-------------------------------------------|--------------------------------+
                                            | child processes, JSON lines
                          datv-hackrf-rx   datv-sdr-rx   datv-hides-rx  ...
                                |
                                +--> MPEG-TS over UDP --> mpv / VLC / OBS
```

### Back end (Rust, in the Tauri process)

- **Supervisor.** Starts each receiver with `--json --stdin-watch`, keeps its standard input
  open, reads status lines from standard output and log text from standard error, and
  reports how a tool ended; the user starts it again. Several receivers can run at once.
- **Status fan-out.** Parses each status line once and forwards it to every window that
  subscribed. Spectrum data goes over a Tauri channel as binary, not as JSON text, so a fast
  update rate does not cost the front end a parse per frame.
- **Tool discovery.** Finds the tools shipped with the GUI (Tauri sidecars) and, optionally,
  tools on the `PATH`, and asks each to describe itself.
- **Settings.** Named presets per tool (for example "WW7ATS 435.25, 2 MHz"), stored as plain
  JSON in the user's configuration folder.

The back end never links the demodulator or driver crates. It only runs the tools.

### Front end (TypeScript)

React with TypeScript and Vite, the same stack as AirWSJT-X, so the two projects share
habits and tooling. Drawing is plain canvas (WebGL if the waterfall needs it); no charting
library for the spectrum.

### Windows

Each is its own operating-system window that can be moved to another monitor, opened more
than once for different receivers, and closed without stopping the receiver.

| Window | Shows | Needs |
| --- | --- | --- |
| Receivers | The tools found, the radios each can open, start and stop, presets, one row per running receiver with lock and SNR | Tool description |
| Controls | The parameters of one receiver, built from its description: frequency, bandwidth, standard, gains, outputs | Tool description |
| Spectrum | Spectrum trace and waterfall, channel marker, peak hold, level scale; click to tune | Spectrum in status (exists for HackRF); live retune for click-to-tune |
| Signal | Lock, standard and TPS, SNR and bitrate history, packet errors, input level and clipping | Status (exists) |
| Log | The tool's messages, and the exact command line the GUI started | Nothing new |
| Constellation | Received constellation points | New: demodulator must export points |
| Video | A preview of the picture | See "Video" below |

The first four and the log are the first release. Constellation and video come later.

### How a tool describes itself (new, in the tools)

A `--describe` flag on every receiver prints one JSON document:

- the tool's name, version and the hardware it drives;
- each parameter: flag, type, unit, range or choices, default, and whether it can be changed
  while running;
- what the tool can output (UDP, file) and what its status carries (spectrum yes or no,
  constellation yes or no);
- the version of the status format it emits.

This belongs in the shared contract and is generated from the same definitions
the command line uses, so the description cannot drift from the real flags.

### Changing parameters while running (new, in the tools)

For click-to-tune and live gain control, a tool accepts commands as JSON lines on standard
input (which the GUI already holds open for `--stdin-watch`): set frequency, set gain, and so
on, limited to the parameters the description marks as changeable. Until a tool supports
that, the GUI restarts it with new arguments, which is slower but works with today's tools.

### Video

The tools stop at the transport stream on purpose, and the GUI respects that. First: a
"Watch" button that starts the user's player (mpv, VLC) on the receiver's UDP output. Later,
if wanted, an embedded preview; a web view cannot play MPEG-TS directly, so that needs either
a bundled player or a decoder in the back end, and is its own decision.

## Packaging and release

- The GUI lives in this repository under `apps/datv-gui`, so the GUI and the tools it ships
  are always built from the same commit.
- Each package bundles the receivers as Tauri sidecars, so a user installs one thing.
- The release workflow gains a GUI job per system: Windows installer, Linux AppImage and
  `.deb`, macOS `.dmg`. The command-line packages stay as they are.
- Linux builds need the WebKitGTK development packages on the build machine; the tools do
  not, and their CI jobs stay free of that.
- Signing: Windows and macOS warn about unsigned applications more loudly than about
  unsigned command-line programs. Signing needs certificates and is a decision for the owner.

## Licence

The GUI is GPL-3.0-or-later like the rest. Tauri and the planned front-end libraries are MIT
or Apache-2.0, which is compatible; `cargo deny` and a front-end licence check enforce it. The
GUI does not link OnAir-derived code, but it ships programs that do, so its About window
shows the OnAir attribution lines and the packages carry `NOTICE.md` and
`ADDITIONAL-TERMS.md`.

## Testing

- **A fake receiver.** A small program that takes the same flags, describes itself, and
  emits recorded or generated status lines, including spectra. The GUI's tests and CI run
  against it, so no test needs a radio and the GUI can be developed without one.
- Back end: unit tests for the supervisor (start, stop, crash, restart, a tool that hangs)
  against the fake receiver.
- Front end: component tests on the three systems, and on Linux and Windows the built application
  driven through WebDriver (`apps/datv-gui/e2e`). Playwright cannot drive the web views Tauri
  uses on Linux and macOS.
- By hand before a release: each window against a real HackRF, recorded in the changelog.

## Phases

| Phase | What | Depends on |
| --- | --- | --- |
| G0 | `--describe` and the status contract in the tools; the fake receiver | `docs/CLI.md`, `docs/STATUS.md`, `datv-rx-cli` |
| G1 | Application skeleton: Tauri project, supervisor, Receivers and Log windows, CI on three systems | G0 |
| G2 | Controls window built from the tool's description; presets | G1 |
| G3 | Spectrum and Signal windows | G1 |
| G4 | Packaging with bundled tools; GUI job in the release workflow; first GUI release | G2, G3 |
| G5 | Live parameter changes over standard input; click-to-tune | G3 |
| G6 | Second receiver in the GUI (the board receiver), proving the GUI is generic | PLAN.md phase 3 |
| Later | Constellation window, video preview | |

G6 is the real test of "generic": if adding the second tool needs GUI code, the description
format is wrong and gets fixed there.

## Open decisions

1. **Name.** `datv-gui` is a placeholder.
2. **Front-end stack.** React is assumed, to match AirWSJT-X.
3. **Signing.** Whether to buy and use code-signing certificates for the GUI packages.
4. **Embedded video.** Whether the GUI should ever show the picture itself, or always hand
   off to a player.
5. **Relationship to HiDesReceiver.** The C# application already has a HackRF spectrum
   window. Whether this GUI replaces that part, or the two coexist.
