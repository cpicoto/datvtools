# Renderer recipes

The receivers stop at the transport stream; a player shows it. These are command lines for
common players, over UDP and over a named pipe, with the options that cut the delay for a
live repeater.

The receiver sends the stream as UDP datagrams of 7 TS packets (1316 bytes), the usual size
for TS over UDP, so any player that reads `udp://` works. Start the receiver first or the
player first: UDP needs no connection, and the receiver ignores "nobody is listening" while
the player restarts.

```
datv-hackrf-rx --freq 435.25 --bw 2 --udp 127.0.0.1:5600
```

To watch on another computer, send to that computer's address instead of `127.0.0.1`, and
make the player listen on all interfaces: `udp://@:5600` in VLC (in VLC's syntax an address
before the `@` names the sender), `udp://0.0.0.0:5600` in mpv and ffplay.

## How these were tested

The test stream was a generated H.264 + MP2 MPEG-TS sent at real time in 1316-byte UDP
datagrams (`ffmpeg -re ... -f mpegts "udp://127.0.0.1:5600?pkt_size=1316"`), the same
packaging the receiver uses, on Ubuntu 24.04 (x86_64), without a screen. What each run showed
differs by player, so the table says it per cell. Nobody looked at a picture, **the delay was
not measured**, and no real radio signal was involved.

| Player | Version | UDP | UDP, low delay | Named pipe |
| --- | --- | --- | --- | --- |
| mpv | 0.37.0 | decoded video and audio frames (`--vo=null --ao=null`) | the same, with `--profile=low-latency` and with `--untimed` | decoded video frames (pipe written by FFmpeg) |
| ffplay (FFmpeg) | 6.1.1 | played under Xvfb: streams found, playback clock advancing | the same, with the options below | not tested |
| VLC | 3.0.20 | TS demuxer and H.264 decoder started (dummy outputs); frames not confirmed | `--network-caching=200` accepted; frames not confirmed | not tested |
| OBS Studio | none | not tested | not tested | not tested |

Also checked: `datv-hackrf-rx --ts-out` writes into a named pipe and exits normally.

When you test a recipe on another system or version, add it to the table.

## mpv

```
mpv udp://127.0.0.1:5600
```

Low delay:

```
mpv --profile=low-latency udp://127.0.0.1:5600
```

`--profile=low-latency` turns off mpv's input buffering and shortens the stream analysis at
start. Adding `--untimed` shows each frame as soon as it is decoded instead of pacing by
timestamps, which cuts a little more delay, but the mpv manual warns it can disrupt playback
when the stream carries audio or arrives unevenly; try it only for a steady stream without
audio.

## ffplay

```
ffplay udp://127.0.0.1:5600
```

Low delay:

```
ffplay -fflags nobuffer -flags low_delay -framedrop -probesize 32768 -analyzeduration 500000 udp://127.0.0.1:5600
```

`-probesize` and `-analyzeduration` shorten the stream analysis at start (by default ffplay
may read up to 5 seconds before it shows anything). If ffplay starts without sound or picture,
raise them.

## VLC

```
vlc udp://@:5600
```

Low delay: VLC buffers network input for 1000 ms by default. Lower it:

```
vlc --network-caching=200 udp://@:5600
```

In the VLC window: Media > Open Network Stream, enter `udp://@:5600`, tick Show more options
and set Caching to 200 ms. Very low values can make the picture break up on a busy computer.

## OBS Studio

Not tested. The usual way: add a **Media Source**, untick Local File, set Input to
`udp://127.0.0.1:5600`, leave Input Format empty, and set Network Buffering to 0 MB for the
least delay. Tick "Restart playback when source becomes active". If you test it, add the
version to the table.

## Named pipe (Linux and macOS)

The receivers print their status on standard output, so the transport stream cannot go to
standard output as well. Use a named pipe instead:

```
dir=$(mktemp -d) && mkfifo "$dir/datv.ts" &&
  { datv-hackrf-rx --freq 435.25 --bw 2 --ts-out "$dir/datv.ts" &
    mpv --profile=low-latency "$dir/datv.ts"; }
```

The pipe goes in a new private directory, and the receiver starts only if the pipe was
created: `--ts-out` overwrites an ordinary file of the same name.

The receiver waits for the player to open the pipe before it starts the radio. When the player
closes the pipe, the receiver's next write fails and the receiver stops with exit code 1, so
restart both together. UDP does not have that problem and is the better choice for a player
that is restarted on its own.

On Windows, use UDP: these recipes were not tried with Windows named pipes.
