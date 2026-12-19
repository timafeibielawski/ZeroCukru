# Changes to unsafe-libopus 0.2.0

This is `unsafe-libopus` 0.2.0 (libopus 1.3.1 transpiled to Rust by c2rust,
BSD-3-Clause, by DCNick3) with one fix. The workspace uses it through
`[patch.crates-io]` in the root `Cargo.toml`. Drop this directory and the
patch entry once upstream publishes a release with the fix.

## Packet-loss concealment returned full-scale audio

`silk_PLC_conceal` (`src/silk/PLC.rs`) and `silk_CNG` (`src/silk/CNG.rs`)
clamp their output with `silk_SAT16`. c2rust expanded the lower bound of the
clamp as `0x8000`, which is +32768 in Rust, where the C source means
`(opus_int16)0x8000`, which is -32768:

```rust
// before: any value below 32768 (that is, every sample) became 32768
if x < 0x8000 { 0x8000 } else { x }
// after
if x < -0x8000 { -0x8000 } else { x }
```

So every frame the SILK or Hybrid decoder made up for a lost packet
(`decode(None)`, or `decode(.., fec = true)` when the next packet carried no
redundancy) was a constant +32767, then the frames after it decayed out of
that corrupted state. Voice calls at speech bitrates use SILK/Hybrid, so every
lost packet was heard as a loud pop. CELT-only streams were not affected.

Six places changed (three in each file). Nothing else in the crate matches the
pattern. The only other edit is the lint allowances at the top of `src/lib.rs`
(newer compilers deny `dangerous_implicit_autorefs` in the transpiled code,
and a path dependency is no longer lint-capped the way a registry one is).

`crates/zc-voice/src/opus.rs` has a regression test (`lost_packets_are_
concealed_at_speech_level`) that fails with the unpatched crate.
