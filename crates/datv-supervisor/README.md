# datv-supervisor

What a program needs to drive the receivers, without knowing any of them: the desktop
application (`apps/datv-gui`) is built on it. It links no demodulator and no driver; it only runs
the programs, by the contract in [docs/CLI.md](../../docs/CLI.md) and
[docs/STATUS.md](../../docs/STATUS.md).

- `tools`: finds programs named `datv-*-rx` in folders, runs `--describe` on each, and `--list`
  for the radios.
- `supervisor`: starts receivers with `--json --stdin-watch`, several at once, reads their status
  lines and messages, and reports how each one ended. To stop one it closes its standard input,
  so that the receiver stops the radio itself, and ends the process only if that takes longer
  than 8 s.

The supervisor is tested against `datv-fake-rx`, in `bins/datv-fake-rx/tests/supervisor.rs`.
