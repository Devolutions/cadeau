# Porting notes

This crate replaces two functions from `libxpp/XppYCbCr.c`. The other `libxpp` conversions
(YCoCg, A710, Halide and SIMD) are not exported by `xmf.dll`. They are in `xmf-xpp`.

## API

| C | Rust |
|---|---|
| `Xpp_RGBToYCbCr420_8u_P3AC4R` | `bgra_to_yuv420`, `bgra_to_yuv420_rect` |
| `Xpp_YCbCr420ToRGB_8u_P3AC4R` | `yuv420_to_bgra`, `yuv420_to_bgra_rect` |
| none | `scalar::bgra_to_yuv420`, `scalar::yuv420_to_bgra`: slow versions that define the results |
| `XppStatus`, always success | `Result<(), ConvertError>` |

The C names say RGB, but the bytes are in B, G, R, A order.

## Preserved quirks

- The luma factors add up to 255/256, so white has a luma of 254.
- At an odd width or height, the last blocks have 1 or 2 pixels instead of 4. C still divides
  their sum by 4, so the chroma of these edges is weaker than it should be.
- The average color of a block is rounded down before the chroma is computed.
- The alpha byte is ignored on input and is always 255 on output.

## Differences

- `Xpp_YCbCr420ToRGB_8u_P3AC4R` computes `lastRow` but never uses it. At an odd height it reads
  one more row of luma and writes one more row of BGRA than the frame has, which is out of
  bounds if the buffers are not padded. The Rust version stops at the last row. At an odd width,
  C already skips the extra column, and so does Rust.
- Strides shorter than a row, short buffers and sizes that overflow give an error. C trusts its
  arguments.
- The rectangle functions are new. A rectangle with odd edges is grown to whole 2x2 blocks, so
  the result is always the same as converting the whole frame.

`Xpp_RGBToYCbCr420_8u_P3AC4R` has no out of bounds access: it tests for the odd edges.

## How the recorder uses it

`XmfRecorder_Update` ignores the update rectangle that it receives: it converts the whole frame
each time. `XmfWebM_EncodeXRGB` ignores its `x` and `y` too, and would write any area at the top
left corner of the image. So `bgra_to_yuv420` is all that is needed for the same behavior, and
`bgra_to_yuv420_rect` would allow converting only what changed.

## Speed

BGRA to YCbCr uses the `wide` crate, whose 128-bit vectors are SSE2 on x86-64 and NEON on arm64.
YCbCr to BGRA is plain code that the compiler vectorises. The alternatives that were timed for
BGRA to YCbCr, on whole 1920x1200 frames:

- Plain code, in several forms: the compiler vectorised it badly or not at all. At best 1.7 times
  as fast as C, and sometimes slower than C after a small change.
- The same code built for AVX2 at run time with `pulp`: no faster on whole frames.
- `fearless_simd`, `archmage` and `wide` 0.8 or later were not tried, as they need Rust 1.89 or
  later. The workspace supports 1.74.

Run `cargo run --release -p xmf-color --example compare_speed` to time it again.

## Tests

The C code has no tests for these functions. The new ones are:

- `tests/scalar_and_simd.rs`: the fast versions against the scalar ones, over sizes, strides,
  rectangles and colors. Two ignored tests try all 16 million colors, and take under a second
  with `cargo test --release -p xmf-color -- --include-ignored`.
- `tests/reference_dll.rs`: both functions against the C ones, including the bytes between rows.
  Needs `XMF_REFERENCE_LIBRARY` (path of `xmf.dll`), or `build-deps/reference/xmf.dll` in the
  repository. Also compares real frames if `XMF_SAMPLE_FRAMES` is a folder of 32-bit BMP files.
  Without a DLL, these tests are skipped.
