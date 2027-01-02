# Test data

A synthetic sound (pulses, noise and pauses through three resonances, 0.96 s, no recording of
anybody), encoded with `c2enc` and decoded with `c2dec` of Codec 2 at commit 19e36ba, for each mode:

- `<mode>.bit`: the codec frames as `c2enc <mode>` writes them.
- `<mode>.raw`: what `c2dec <mode>` makes of them, 16-bit little-endian samples at 8 kHz.
