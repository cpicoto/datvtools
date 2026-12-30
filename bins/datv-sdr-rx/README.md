# datv-sdr-rx

Receives from a LibreSDR / PlutoSky board running the WW7ATS DVB-T firmware. The board tunes
and demodulates; this program reads the transport stream it produces, reports lock and the
service name, and re-serves the stream over UDP. It does not tune the board yet.

```
datv-sdr-rx --url http://192.0.2.10:8088/stream.ts --udp-out 127.0.0.1:5600
datv-sdr-rx --udp-listen 0.0.0.0:1234 --udp-out 127.0.0.1:5600
datv-sdr-rx --url http://192.0.2.10:8088/stream.ts --probe-two-clients
```

- `--udp-out` (repeatable) sends the whole stream; `--program-forward IP:BASEPORT` sends
  program n of the PAT to `BASEPORT + n`.
- Status: `GET /status` and `GET /health` on `--status-listen` (default `127.0.0.1:18092`,
  loopback unless `--allow-remote-status`). On start it prints one JSON line,
  `{"event":"listening","status_url":...,"health_url":...,"board_id":...}`, and
  `{"event":"stopped"}` when it ends.
- The pairing token comes from the environment variable named by `--token-env` (default
  `DATV_SDR_TOKEN`) or from `--token-file`, never from the command line.
- `--exit-on-stdin-eof` stops it when the program that started it goes away.

The flags will move onto the shared contract (docs/CLI.md) with these names kept as
aliases.

## Source

Imported as a snapshot from `cpicoto/HiDesReceiver`, branch `feature/rust-port`, commit
`2e8d929` (`rust/crates/datv-sdr/src/bin/datv-sdr-rx.rs`). Changed in the import: `--settings`,
`--config-dir` and `--address` (which read the C# app's settings files) and `--log-dir` (file
logging through `datv-log`) are gone; log messages go to standard error.
