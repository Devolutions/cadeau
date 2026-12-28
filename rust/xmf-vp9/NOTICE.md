# Third-party code

## Decoder

`src/codec` comes from the `filmcraft-vp9` crate, version 0.9.0, with the bit reader rewritten after the one of `filmcraft-bitstream` 0.9.0.

- Source: <https://crates.io/crates/filmcraft-vp9/0.9.0> and <https://crates.io/crates/filmcraft-bitstream/0.9.0>, commit `14e56d8d6213965e3e14ab25b4eb6169f92a7cb7` according to the packages.
- License: `MIT OR Apache-2.0`, as this repository. The packages have no license file and name no copyright holder. See [`LICENSE-MIT`](../../LICENSE-MIT) and [`LICENSE-APACHE`](../../LICENSE-APACHE) for the text of the licenses.

Changes made here:

- Removed: decoding of several frames in parallel, draft modes, statistics, color conversion, and the dependencies (`rayon`, `thiserror`, `filmcraft-bitstream`).
- Ported from Rust 1.95 (edition 2024) to Rust 1.74 (edition 2021).
- Tile columns and the loop filter run on scoped threads of the standard library.
- With one thread, the frame is decoded and filtered in place. Predictions go directly to the frame. The loop filter skips uniform areas.
- Errors, recovery after an error, and the choice of the frame to show follow libvpx 1.10.0.
- Motion vectors that libvpx refuses are errors.
- The unused buffers are freed when the frame size or format changes, including those of frames released later.
- The size limit is a number of pixels chosen by the caller, instead of 16384 pixels per axis. Failed allocations of frame buffers are errors.
- The inverse transforms for 8-bit samples were written again, to compute like the vector functions of libvpx.

## Encoder and inverse transforms

`src/codec/transform8.rs` follows the inverse transforms of libvpx 1.10.0. `src/encoder` is a translation of its VP9 encoder to Rust, limited to what XMF can use. It shares tables, probabilities and the inverse transforms with the decoder.

- Source: <https://chromium.googlesource.com/webm/libvpx>, tag `v1.10.0`.
- License: BSD-3-Clause, in [`LICENSE-libvpx`](LICENSE-libvpx), with the patent grant of [`PATENTS-libvpx`](PATENTS-libvpx).
