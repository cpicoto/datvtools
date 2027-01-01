# Status contract

> **Agreed.** `datv-hackrf-rx` already prints most of this; the "Today" column and
> notes say what each program does now. `datv-rx-cli` builds the rest.

With `--json`, a receiver prints one JSON object per line on standard output, every
`--status-ms` milliseconds, until it stops. Other programs parse these
lines, so they are an interface: a field is never renamed or removed and never changes meaning
or unit. Fields are added.

## Lines

- A **status line** has no `event` field.
- An **event line** has an `event` field naming the event, and is printed when it happens.
- A reader ignores fields it does not know, and lines that are not JSON objects.

## Version

Every status line carries `"status_version": 1`. Adding a field does not change the version;
the version changes only if a field's meaning had to change, which this contract forbids, so
it is expected to stay 1. Today no program prints `status_version`; a line without it is
version 1.

## Common fields

Every receiver on this contract fills the fields it can and sends the others with the empty
value shown. A reader treats a missing
field as its empty value: lines from programs not yet on the contract (version 1 all the same)
lack some fields.

| Field | Type | Empty | Meaning |
| --- | --- | --- | --- |
| `status_version` | integer | | `1`. |
| `t_s` | number | | Seconds since the receiver started, when this line was made. |
| `source` | string | `""` | What is being received: the device (`HackRF One <serial>`, a board name) or the input file. |
| `running` | bool | `false` | The receiver is running its input: the radio is streaming, or the network reader is connected or retrying a lost connection (`error` then says why). Not proof that data flows; `ts_locked` and `ts_mbps` say that. |
| `error` | string | `""` | The last problem, for people. Empty when there is none. |
| `frequency_mhz` | number | `0` | Channel centre being received. |
| `bandwidth_mhz` | number | `0` | Channel bandwidth. |
| `standard` | string | `""` | `"DVB-T"`, `"DVB-T2"`, `"FM-ATV"`, `"AM-ATV"` (these two only when asked for, or with `--auto`), or `"searching"` while looking for a signal. |
| `ts_locked` | bool | `false` | Transport stream packets are coming out. |
| `tps` | string | `""` | The received mode for people (for example `"2K QPSK 1/2 GI 1/4"`). Not for parsing. |
| `snr_db` | number | `0` | Signal-to-noise ratio (or the hardware's MER estimate), dB. |
| `ts_mbps` | number | `0` | Transport stream bit rate coming out, Mbit/s. |
| `ok_packets` | integer | `0` | TS packets that came through error correction (DVB-T: Reed-Solomon decoded, clean or corrected). A counter, not a total since start: it can go back to 0 when the receiver restarts its demodulator (reacquisition, new mode). A reader that wants a total adds up across such drops. |
| `bad_packets` | integer | `0` | TS packets that failed error correction or were lost in blocks that did not decode. Can go back to 0 like `ok_packets`. |
| `service_name` | string | `""` | Service name from the stream's SDT, when there is one. Always filled when the stream carries one (reading it costs next to nothing at these rates). |
| `spectrum` | object or null | `null` | The input spectrum (below), on receivers that measure one. |
| `signals` | array | `[]` | The DATV signals found in the input, strongest first (below), on receivers that look for them. |
| `hardware` | object | `{}` | Fields only this hardware has (below). |
| `channels` | array | `[]` | One object per channel delivered (below); the top-level channel fields repeat the first. |

### `channels`

Every status line also carries `channels`: one object per channel the receiver delivers, in
the order they were asked for. Each holds that channel's fields, with the same names, types,
empty values and meanings as above: `frequency_mhz`, `bandwidth_mhz`, `standard`, `ts_locked`,
`tps`, `snr_db`, `ts_mbps`, `ok_packets`, `bad_packets`, `service_name`. Fields only one
receiver has go under each channel's own `hardware`.

The top-level fields of the same names repeat `channels[0]`, so a reader that knows one channel
only keeps working; a reader that handles several reads `channels`. A single-channel receiver
sends `channels` with one element. The input's fields (`source`, `running`, `error`,
`spectrum`, the input's hardware fields) appear once, at the top level.

Of `datv-hackrf-rx`'s existing top-level fields (see `hardware` below), the radio's are shared
and stay once at the top level: `radio_rate`, `filter_hz`, `lna_db`, `vga_db`, `amp`,
`input_dbfs`, `clip_fraction`, `dropped_transfers`, `transfer_errors`. The demodulator's are
per channel: `cfo_hz`, `clock_ppm` and `reacquisitions` keep their top-level place with
channel 0's values, and every channel object carries its own under its `hardware`.

```json
{"status_version":1,"t_s":30.0,"source":"HackRF One 0000000000000000a1b2c3d4e5f60708","running":true,"error":"",
 "frequency_mhz":435.25,"bandwidth_mhz":2.0,"standard":"DVB-T","ts_locked":true,"...":"channel 0 repeated",
 "channels":[
  {"frequency_mhz":435.25,"bandwidth_mhz":2.0,"standard":"DVB-T","ts_locked":true,"tps":"2K QPSK 1/2 GI 1/4","snr_db":18.4,"ts_mbps":2.488,"ok_packets":10433,"bad_packets":0,"service_name":"EXAMPLE","hardware":{}},
  {"frequency_mhz":437.75,"bandwidth_mhz":1.7,"standard":"DVB-T2","ts_locked":false,"tps":"","snr_db":0,"ts_mbps":0,"ok_packets":0,"bad_packets":0,"service_name":"","hardware":{}}
 ],
 "spectrum":{"...":"once, for the whole input"}}
```

One line per interval, not one per channel: the line is one snapshot of every channel, and the
input's fields and spectrum are sent once.

### `spectrum`

```json
{"center_mhz": 437.0, "span_mhz": 9.142857, "channel_mhz": 435.25, "channel_bw_mhz": 2.0, "bins_db": [-61.2, -60.8, ...]}
```

`bins_db` is the power in dBFS per bin across `span_mhz` around `center_mhz`, lowest frequency
first; `datv-hackrf-rx` sends 1024 bins averaged over about 250 ms. `channel_mhz` and
`channel_bw_mhz` mark the channel inside the span. With `--view-from` and `--view-to`, `center_mhz`
and `span_mhz` are those of the part shown, the number of bins varies (1024 to about 2050, fewer only
for a view under about 0.6 MHz), and a bin is narrower, so the noise in it is lower.

### `signals`

```json
[{"centre_mhz": 1265.001, "occupied_mhz": 0.1187, "level_db": 34.6,
  "candidates": [{"bandwidth_mhz": 0.125, "standards": ["DVB-T", "DVB-T2"]}]}]
```

What looks like a DVB-T or DVB-T2 channel in the whole input, strongest first, whether or not it
is the channel being received:

- `centre_mhz`: the middle between its edges. `occupied_mhz`: the width between them.
- `level_db`: its power density over that of the noise beside it.
- `candidates`: the bandwidths its width fits, best first, never empty; for each, the standards
  sent in it. To receive the signal, tune to `centre_mhz` with that bandwidth. The width does not
  tell the standard (except 1.7 MHz), and a signal listed here may be of a kind the receiver
  cannot decode.

`datv-hackrf-rx`, `datv-rtlsdr-rx` and `datv-pluto-rx` measure them on a finer spectrum than the one it sends, once a second (every
0.25 s while it scans). [CLI.md](CLI.md) (`--auto`) says what it finds and what it leaves out.

With `--auto`, `frequency_mhz` is always the frequency asked for (`cfo_hz` says how
far off the signal is). While it scans, `standard` is `"searching"` and `bandwidth_mhz` is `0`; the
other channel fields are empty. While it tries or decodes a signal, they are that signal's.
`signals` still lists every signal in the input, also those on other frequencies (those below 62.5 kHz only within 14 ppm of it, or 5 kHz if that is more). `radio_rate` and `filter_hz` change with it.

### `hardware`

Fields only one kind of hardware has go under `hardware`, so the common fields stay common.
Each receiver documents its own in its README.

`datv-hackrf-rx` printed its hardware fields at the top level before this contract existed,
and the C# HiDesReceiver app reads them there. They stay at the top level only (not copied
under `hardware`, which would give two places to keep in step), unchanged, for good:
`radio_rate`, `filter_hz`, `lna_db`, `vga_db`, `amp`, `input_dbfs`, `clip_fraction`,
`dropped_transfers`, `transfer_errors`, `cfo_hz`, `clock_ppm`, `reacquisitions`. With several
channels, the last three are channel 0's and each channel's own are under its `hardware`
(see `channels`). Fields it adds from now on go under `hardware`.

For analogue television `datv-hackrf-rx`, `datv-pluto-rx` and `datv-rtlsdr-rx` have `hardware.atv`. With
`--auto` it is there only while such a signal is decoded:
`{"deviation_mhz": 4.0, "inverted": false, "colour": true, "sound_mhz": 6.5, "sound_deviation_khz": 48.3, "filter_mhz": 17.0}`.
`deviation_mhz` is from the sync tips to peak white, and 0 for AM; `inverted` says that the sync is at the
high frequency, for AM at the low power (positive modulation); `sound_mhz` is how far above the picture
the sound heard is, `null` without one; `sound_deviation_khz` its peak in
the last 50 ms, a little high on a noisy signal; `filter_mhz` is the width of the channel filter now, less than `bandwidth_mhz` when only a
narrower one gives a picture. Of the common fields, `snr_db` is then peak white over the noise in the picture,
`cfo_hz` how far the middle of the video signal is from the channel's (it follows the transmitter's
deviation and levels: a few hundred kHz mean nothing; for AM it is how far the picture carrier is from
`--freq`), `ok_packets` counts the packets made, and
`bad_packets` stays 0, as there is no error correction. `signals` is empty.

`datv-rtlsdr-rx` has been on the contract from the start, so its fields are under `hardware` only:
`tuner`, `gain_db` (the tuner gain now; `null` for a recording), `gain_auto` (it follows the input
level), `bias_tee`, `radio_rate`, `input_dbfs`,
`clip_fraction`, `dropped_transfers`, `transfer_errors`, `cfo_hz`, `clock_ppm`, `reacquisitions`. The
ones `datv-hackrf-rx` has too mean the same. It does not send `channels`, `service_name` and the
`stopped` event yet; they come with `datv-rx-cli`.

`datv-pluto-rx` does the same. Its fields: `model`, `firmware`, `input` (the receiver input, 1 or 2),
`gain_db` (`null` for a recording), `gain_auto` (the radio sets the gain), `radio_rate`, `filter_hz`,
`input_dbfs`, `clip_fraction`, `dropped_transfers` (buffers the PC did not take in time, and overflows of
the radio because the network did not; an overflow counts as one, however long; not counted while
scanning), `cfo_hz`, `clock_ppm`, `reacquisitions`.

## Events

| `event` | When | Other fields |
| --- | --- | --- |
| `stopped` | Last line before a clean exit. | `reason`: `"signal"`, `"seconds"`, `"stdin"`, `"input_ended"`, `"request"` (a stop asked over the receiver's own control interface, such as `datv-sdr-rx`'s `POST /shutdown`); for exit code 1, `"error"` with `error` set. |

Today no receiver prints `stopped` as a status line; `datv-sdr-rx` prints `{"event": "stopped"}`
without a `reason`. It arrives with `datv-rx-cli`.

`datv-sdr-rx` also prints `listening` (with `status_url`, `health_url`, `board_id`) when its
HTTP status endpoint is up; that stays.

## Which fields each program fills

| Field | `datv-hackrf-rx` today | `datv-sdr-rx` today (from its HTTP `/status`) |
| --- | --- | --- |
| `status_version` | not yet | not yet |
| `t_s`, `channels` | not yet | not yet |
| `source` | yes | `board_id` (its `source` is the input kind, `board_daemon`, `repeater_output` or `udp`, and `input` the URL or address) |
| `running` | yes | `running` |
| `error` | yes | `stream_error` / `board_error` |
| `frequency_mhz`, `bandwidth_mhz` | yes | `board.frequency_mhz`, `board.bandwidth_mhz` (reported by the board; it does not tune) |
| `standard` | yes | no: the board does not report it |
| `ts_locked` | yes | `locked` |
| `tps` | yes | partly: `board.fec_rate` |
| `snr_db` | yes | `board.snr_est_db` |
| `ts_mbps` | yes | `bitrate_kbps` / 1000 |
| `ok_packets`, `bad_packets` | yes | `board.ok_packets`, `board.bad_packets` |
| `service_name` | not yet (the SDT is in the stream; `datv-ts` can read it) | `service_name` |
| `spectrum` | yes | no |
| `signals` | yes | no |
| `hardware` | not yet (see above) | would hold `rssi_db`, `gain_db`, `gain_mode`, `net_lock`, `reconnects`, `bytes_in`, outputs |

`datv-sdr-rx` serves its status over HTTP today and prints no status lines; under the contract
it adds the JSON lines and keeps the endpoint.

## Example

```json
{"status_version":1,"t_s":12.0,"source":"HackRF One 0000000000000000a1b2c3d4e5f60708","running":true,"error":"","frequency_mhz":435.25,"bandwidth_mhz":2.0,"standard":"DVB-T","ts_locked":true,"tps":"2K QPSK 1/2 GI 1/4","snr_db":18.4,"ts_mbps":2.488,"ok_packets":10433,"bad_packets":0,"service_name":"EXAMPLE","spectrum":null,"hardware":{},"radio_rate":9142857.142857144,"filter_hz":6000000,"lna_db":32,"vga_db":24,"amp":false,"input_dbfs":-21.3,"clip_fraction":0.0,"dropped_transfers":0,"transfer_errors":0,"cfo_hz":312.0,"clock_ppm":0.4,"reacquisitions":0}
```

## Decided in review

1. `datv-hackrf-rx`'s existing hardware fields stay at the top level only.
2. `service_name` is always filled when the stream carries one.
3. Every status line carries `t_s`, seconds since start.
4. Several channels from one input: one line per interval with a `channels` array; the
   top-level channel fields repeat the first channel (see `channels`). This replaced an
   earlier "one line per channel" decision before anything was built on it.
