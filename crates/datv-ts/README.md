# datv-ts

A sans-io port of `LibreSDR/TsStreamMonitor.cs`. It takes MPEG-TS bytes from the SDR board's
`/stream.ts` or from UDP/RTP and works out lock, the station identity (SDT service name =
callsign, and provider) and PAT/PMT information. It does no I/O: callers pass in bytes with a
monotonic `Duration` timestamp.

```rust
let mut ts = TsMonitor::new();                 // 1500 ms lock timeout (C# default)
let ev = ts.feed(now, &http_chunk);            // byte stream, any chunking (HTTP /stream.ts)
let ev = ts.feed_datagram(now, &udp_payload);  // one UDP datagram, raw TS or RTP/TS
let ev = ts.tick(now);                         // call every 500 ms: this is where unlock is detected
let st = ts.status();                          // TsStatus snapshot (the C# TsStatus)
```

The events are `Locked{generation}`, `Unlocked{generation}`, `PatChanged`, `PmtChanged`,
`ServiceChanged{service_id, name, provider}`, `ProgramsChanged{count}` and `Stats(TsStats)`.
When a datagram causes a lock, its PSI events come after `Locked`.

## Source

Imported as a snapshot from `cpicoto/HiDesReceiver`, branch `feature/rust-port`, commit
`2e8d929` (`rust/crates/datv-ts`).

## Not ported (I/O, belongs in the sidecar)

- Sockets, the HTTP reconnect loop (2 s retry), `HttpStreamError` texts, and forwarding the
  whole stream over UDP.
- Re-sending each program as its own single-program TS (`SetProgramForward`, the
  single-program PAT, the 20 ms flush). Program PIDs and per-program bitrate are ported.
- Identity confirmation is consumer logic in `LibreSDRForm.ReportLockState` and goes into
  `datv-core::identity`. It works like this: a new `LockGeneration` starts an unconfirmed
  identity. The identity is confirmed as soon as `sdt_seen` is true, or with an empty name after
  `IDENTITY_CONFIRM_HOLD` (10 s). The callsign is `service_name.Trim()`, with no case change;
  MDIHost compares callsigns case-insensitively. A confirmed empty name means "no redirect"
  (fail safe).

## C# behaviour kept on purpose, even where odd

Lock and timing:
- **Lock means at least one non-null packet** (PID != 0x1FFF) arrived in a datagram. PAT, SDT,
  bitrate and quality play no part. Packets with TEI set also count, even though their PID may
  be garbage. A demod sending only null packets never locks.
- **Unlock happens only in `tick()`** (C# `GetStatus`, polled by a 500 ms UI timer). It happens
  when more than `lock_timeout` (1500 ms; exactly 1500 ms still counts as locked) has passed
  since the last datagram with a non-null packet. If a gap ends before the next tick, there is
  no unlock: the same lock session and identity carry on. With the C# 500 ms timer, gaps of
  1.5–2.0 s may or may not unlock depending on the timer phase.
- **All PSI and the CC table are cleared at the start of every datagram that arrives while
  unlocked, and again at unlock.** So a service name always belongs to the current lock session.
  A relock reports the name again (`ServiceChanged`), even when it is the same station.
- `lock_generation` keeps counting across `reset()` (C# `Start`/`StartHttp`), as in the C#. The
  packet counters are cleared by `reset()` but not by an unlock.
- The **bitrate** is the number of whole datagram bytes (including the RTP header and null
  packets) over windows of at least 1 s. It is updated only when data arrives and set to 0 at
  unlock. Its window also runs while unlocked, so null-only input produces a small non-zero
  bitrate. The window restarts at each lock.

Framing:
- `feed` (HTTP): copies the C# reader. It finds the first `0x47` in the buffered bytes, hands
  over whole packets from there in 1316-byte units and keeps the rest. Sync is never confirmed
  over several packets, so a `0x47` in garbage can produce a bogus packet, and even a false lock
  if its "PID" is not 0x1FFF. Inside a unit, a byte that is not `0x47` causes a byte-by-byte
  resync, and the bytes left at the end of that unit are lost. If a unit does not start with
  `0x47`, it is dropped whole, or parsed as RTP if its first byte looks like RTP. Realignment
  happens at the next `feed`.
- `feed_datagram` (UDP): a datagram counts only if byte 0 is `0x47`, or if it is RTP v2 with a
  sync byte right after the header (12 bytes + 4 per CSRC + extension). Anything else is dropped
  whole, with no scan for a sync byte. A partial packet at the end of a datagram is dropped.
  Nothing carries over between datagrams. The RTP sequence number is ignored.

PSI:
- Sections are accepted only if their CRC32/MPEG-2 is valid (and they are at least 8 bytes).
  Nothing else is checked: section_syntax_indicator, current_next_indicator, version (except
  for the program list) and section_number are all ignored. Only SDT-actual (0x42) is used.
- Section reassembly ignores the continuity counter. In a packet without PUSI, bytes after a
  completed section are dropped. A section still incomplete after more than 4096 bytes is
  abandoned. `0xFF` where a section would start counts as stuffing.
- CC errors are counted only on packets that carry a payload and do not have TEI set. A
  repeated CC (duplicate) is not an error, and the discontinuity_indicator is ignored.
- **Station name**: this is the service descriptor (0x48) of the first program in the PAT, or of
  any service if no PAT has been seen yet. Failing that, it is the first service descriptor in
  the SDT. Every SDT section overwrites the name, so mid-lock name changes are reported.
- **An empty SDT** (no service descriptor) changes nothing, and `sdt_seen` stays false. The
  consumer then waits 10 s before confirming an empty identity. **A service descriptor with an
  empty (or all-blank) name sets `sdt_seen` and the name to ""**. This confirms an empty identity
  immediately.
- The service name length is limited by the end of the service's descriptor loop, not by the
  end of the descriptor.
- DVB text (`decode_dvb_string`): no selector byte means Latin-1. `0x10` skips 3 bytes but still
  decodes as Latin-1, ignoring the ISO-8859 table. `0x11` is UTF-16BE and `0x15` is UTF-8. Any
  other byte below 0x20 is skipped and the rest decoded as Latin-1. Then control characters and
  U+0080–U+009F are dropped, and the result is trimmed.
- The program list follows only PAT section 0. A program whose (service_id, PMT PID) is still in
  the PAT keeps its PMT data and counters.

Differences from the C#, where it would have thrown: the C# throws `IndexOutOfRange` on a
CRC-valid PMT shorter than 12 bytes, which drops the rest of that datagram (including the lock
update). This port ignores such a PMT and carries on. The parsers never panic on any input; the
fuzz-style tests check this.

## Captures still needed from real boards

Raw `/stream.ts` dumps with wall-clock timestamps per read (or pcap for UDP/RTP), for
`fixtures/ts/`:

1. **Handoff**: station A stops and station B starts on the same frequency, both with and without
   a dropout between them. This shows whether the board keeps sending non-null packets across
   the change (no unlock, so the name changes inside one lock session).
2. **Dropout**: a short fade (< 1.5 s, 1.5–2 s, > 2 s) on the same station, to set the lock
   timeout and tick cadence against real behaviour.
3. **Strong signal / 0% quality**: does the board still output TS (null-only? TEI packets?
   garbage PIDs?) when the demod is saturated? TEI packets lock today.
4. **Empty SDT / no SDT**: transmitters that send no SDT, an SDT without a service descriptor, or
   an empty or blank service name. Also any that use a character-table prefix (`0x05`, `0x10`,
   `0x15`) or lower-case or padded callsigns.
5. **Idle board**: what `/stream.ts` sends with no signal (nothing at all, or null packets?), and
   how long after loss of signal non-null packets stop.
6. The repeater TX `/stream.ts` (multi-program), to check the per-program list and the
   PAT-section-0-only rule.

## Open questions

- Should `feed` also check the timeout, so that the result does not depend on how often `tick`
  is called? The C# checks only in `tick`; this port keeps that behaviour for parity.
- Should TEI-only or garbage-PID streams count as locked? The C# says yes. Real captures (item 3)
  should decide.
