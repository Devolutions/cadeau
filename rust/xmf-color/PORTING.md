# Porting notes

This crate replaces two functions from `libxpp/XppYCbCr.c`. The other `libxpp` conversions
(YCoCg, A710, Halide and SIMD) are not exported by `xmf.dll`. They are in `xmf-xpp`. The C functions are
in `xpp-ffi-ycbcr`, for `xmf.dll` and the static library `xpp`.

## API

| C | Rust |
|---|---|
| `Xpp_RGBToYCbCr420_8u_P3AC4R` | `bgra_to_yuv420`, `bgra_to_yuv420_rect` |
| `Xpp_YCbCr420ToRGB_8u_P3AC4R` | `yuv420_to_bgra`, `yuv420_to_bgra_rect` |
| none | `scalar::bgra_to_yuv420`, `scalar::yuv420_to_bgra`: slow versions that define the results |
| none | `yuv_to_bgra`: all the formats that the video decoders give |
| none | `bgra_to_yuv444`, `yuv444_to_bgra`, `bgra_row_to_yuv444`, `yuv444_row_to_bgra`: see below |
| `XppStatus`, always success | `Result<(), ConvertError>` |

The C names say RGB, but the bytes are in B, G, R, A order.

## Preserved quirks

- The luma factors add up to 255/256, so white has a luma of 254.
- At an odd width or height, the last blocks have 1 or 2 pixels instead of 4. C still divides
  their sum by 4, so the chroma of these edges is weaker than it should be.
- The average color of a block is rounded down before the chroma is computed.
- The alpha byte is ignored on input and is always 255 on output.

## Differences

- The tests compare the rows of the frame with C, and nothing else at an odd height.
- Strides shorter than a row, short buffers and sizes that overflow give an error.
- The rectangle functions are new. A rectangle with odd edges is grown to whole 2x2 blocks, so
  the result is always the same as converting the whole frame.

## Other formats

`yuv_to_bgra` is new. Images in the format of the C functions go through `yuv420_to_bgra`, for the same bytes, and those in 4:4:4
through `yuv444_to_bgra`. The other ones have the formulas of ITU-T H.273, with factors of 16 bits. The result is at most 0.6 away
from the exact color: 0.5 for the rounding, and a little for the factors. Each pixel has the U and V of its block, as in C.

`tests/yuv.rs` compares all the formats with a version in floating point.

## YCbCr 4:4:4

`src/yuv444.rs` is new: C has no such conversion. The factors are the same, with a sample of U and V for each pixel. So the
luma is the same as in 4:2:0, and so is the chroma of blocks of 2x2 pixels with a single color. To BGRA, the result is what
4:2:0 gives for the same Y, U and V. The scalar versions define the results here too.

`yuv_to_bgra` calls `yuv444_to_bgra` for 4:4:4 images with 8 bits, BT.709 and the full range, so there is a single result for the
recordings. The exact colors would differ by one level at most, since the factors of C are rounded.

After both conversions, B, G and R are at most 4 levels away from the original, because of the rounding and of the luma
factors.

## How the recorder uses it

`XmfRecorder_Update` ignores the update rectangle that it receives: it converts the whole frame
each time. `XmfWebM_EncodeXRGB` ignores its `x` and `y` too, and would write any area at the top
left corner of the image. So `bgra_to_yuv420` is all that is needed for the same behavior, and
`bgra_to_yuv420_rect` would allow converting only what changed.

## Speed

Both directions use the `wide` crate, whose 128-bit vectors are SSE2 on x86-64, NEON on arm64 and
`simd128` on WebAssembly. YCbCr to BGRA was plain code before. Rust 1.84.0 vectorises it, but
Rust 1.100.1 does not on x86-64, where it then takes 4 times as long at 1920x1080. With `wide`, both
take 0.4 times as long as the plain code of Rust 1.84.0. The alternatives that were timed for BGRA to
YCbCr, on whole 1920x1200 frames:

- Plain code, in several forms: the compiler vectorised it badly or not at all. At best 1.7 times
  as fast as C, and sometimes slower than C after a small change.
- The same code built for AVX2 at run time with `pulp`: no faster on whole frames.
- `fearless_simd`, `archmage` and `wide` 0.8 or later were not tried, as they need Rust 1.89 or
  later. The workspace supports 1.74.

From BGRA, the sums of all the formulas fit in 16 bits, although the products do not: those of U and V are between -32640 and 32640,
and those of Y between 0 and 65025. So 8 values fit in a vector, instead of 4 with sums of 32 bits. This made BGRA to 4:2:0 1.2 to
1.4 times as fast.

Run `cargo run --release -p xmf-color --example color_speed` to time it again.

## Tests

The C code has no tests for these functions. The new ones are:

- `tests/scalar_and_simd.rs`: the fast versions against the scalar ones, over sizes, strides,
  rectangles and colors. Two ignored tests try all 16 million colors, and take under a second
  with `cargo test --release -p xmf-color -- --include-ignored`.
- `tests/yuv444.rs`: the same for 4:4:4, and what it has in common with 4:2:0.
- `tests/reference_dll.rs`: both functions against the C ones, including the bytes between rows.
  Needs `XMF_REFERENCE_LIBRARY` (path of `xmf.dll`), or `build-deps/reference/xmf.dll` in the
  repository. Also compares real frames if `XMF_SAMPLE_FRAMES` is a folder of 32-bit BMP files.
  Without a DLL, these tests are skipped.
