# datv-fake-rx

A fake receiver for testing programs that drive the receivers (the GUI's process
supervisor, scripts) without a radio. It takes the flags of `datv-hackrf-rx`, answers
`--describe`, and prints generated status lines in the same JSON shape, a spectrum included:
it searches, then locks after `--lock-after` seconds (or never, with `--never-lock`), and can
lose its "radio" after `--fail-after` seconds to exit with code 1. With `--udp` it sends null
TS packets at the TS rate while locked. `--list` gives two made-up radios, and `--ignore-stop` makes
it hang when asked to stop.

```
datv-fake-rx --json --status-ms 250
datv-fake-rx --json --udp 127.0.0.1:5600 --lock-after 1
datv-fake-rx --describe
```

It is for tests only and is not part of a release.
