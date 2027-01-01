# Vendored crates

Six crates of [Symphonia](https://github.com/pdeljanov/Symphonia) 0.5.5
(MPL-2.0), wired in through `[patch.crates-io]` in the workspace `Cargo.toml`:
`symphonia-core`, `symphonia-format-isomp4`, `symphonia-format-caf`,
`symphonia-format-riff`, `symphonia-metadata`, `symphonia-codec-vorbis`.

## Why

Symphonia sized allocations from length fields in the file without checking
them against anything. A crafted file of a few dozen bytes could declare a
table, chunk, element or codebook of terabytes. Rust aborts the process when
an allocation fails, and that is not a panic, so the `catch_unwind` guards in
`lime-audio` cannot stop it. Where the allocation succeeds instead, some of
these eat gigabytes for real. Lime decodes downloaded files automatically
(the Soulseek download check, the loudness scan), so this was a remote crash.

## What changed

The first commit of this directory is the crates.io source, byte for byte.
Every change since is marked with a `Lime:` comment:

- `symphonia-core` `io/mod.rs`: `read_boxed_slice` and
  `read_boxed_slice_exact` grow their buffer as data arrives instead of
  allocating the requested length up front. This covers every caller: MP4
  atoms, Matroska elements, CAF chunks, ID3 and FLAC metadata, packets.
- `symphonia-core` `audio.rs`: `AudioBuffer::new` refuses more than 2^24
  samples (ALAC frame length, MP4 LPCM frames per packet).
- `symphonia-format-isomp4`: `stts`, `stsc`, `stsz`, `stco`, `co64` reserve
  at most 4096 entries ahead; the table still grows to its real size.
- `symphonia-format-caf`: the same for the `pakt` packet table.
- `symphonia-format-riff`, `symphonia-metadata`: three `vec![0; len]`
  buffers read through `read_boxed_slice_exact` instead.
- `symphonia-codec-vorbis`: a codebook may have at most 65536 entries and a
  lookup table of at most 2^20 values (the limits FFmpeg enforces).

`crates/lime-audio/tests/oversized_lengths.rs` holds a reproducer for each.

## Fuzzing

A harness outside this workspace that depends on the Lime crates by path
does not see `[patch.crates-io]` and silently builds the unpatched crates.
Give it the same `[patch.crates-io]` section, pointing at this directory.

## Updating

When moving to a newer Symphonia, check whether upstream bounds these
allocations (run the reproducers against it). If it does, delete this
directory and the `[patch.crates-io]` section; if not, carry the changes over.
