# Reel audio provenance

[简体中文](PROVENANCE.zh.md)

The implementation came from Kira 0.12.5, imported from crates.io on 2026-10-08.
Source: [tesselode/kira](https://github.com/tesselode/kira), revision
`74b3ef0fd8bd15f90e3b469208ee741f04374a62`, directory `crates/kira`.
The original MIT/Apache-2.0 licenses and source copyright notices remain.

Reel maintains the code as `reel-audio`. Local changes cover bounded retirement
of mixed sounds, decoder reservation and cancellation checkpoints, pending seeks
with Opus RFC 7845 80 ms pre-roll, rate-ramp pause/resume state in coherent
cursors, block-constant mixer coefficients, worker-backed batched PCM windows,
and a codec-independent reader contract. Native device output, decoding
factories, and PCM reclamation live in `reel-media`.

The retained Kira subset supplies the mixer, sound transport and shared packet
decoder. Reel removed the upstream streaming scheduler, clock, modulator,
spatial and send tracks, and built-in effects.

`tests/fixtures/short-tone.mp3` is an original synthetic 660 Hz tone under the
crate license. Its priming/padding packets exercise zero-frame decode and EOF.
Reproduce it with FFmpeg 9.0/libmp3lame:

```sh
ffmpeg -f lavfi -i "sine=frequency=660:sample_rate=22050:duration=0.08" -ac 2 -c:a libmp3lame -b:a 64k -map_metadata -1 short-tone.mp3
```

Decoder coverage: `cargo test --locked --offline -p reel-audio --features mp3 mp3_ --lib`.
