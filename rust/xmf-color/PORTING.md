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
| none | `yuv420_to_bgra_rects`, `nv12_to_bgra_rects`, `bgra_to_yuv420_rects`, `yuv444_to_bgra_rects`, `bgra_to_yuv444_rects`: see "Regions" |
| none | `avc444_to_bgra`, `avc444_to_yuv444`, `bgra_to_avc444`: see "The two views of AVC444" |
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

## Regions

`src/regions.rs` is new. Its functions convert a list of rectangles of a large image, for
applications that know which parts change. To BGRA, they write only the pixels of the rectangles, also with odd edges, while the older
`yuv420_to_bgra_rect` writes whole blocks of 2x2 pixels. The result is always the one of the whole image.

The crate starts no thread. `Threads` has a function of the caller that runs a closure on several threads, such as
`Workers::run` of `xmf-threads`. Each thread takes 32 rows of the image at a time, with what the rectangles have in them. So no two
threads write the same rows, even when rectangles overlap, and this needs no unsafe code. Below 131,072 pixels, which take
less than 0.1 ms, only the thread of the caller works.

## 4:4:4 as two 4:2:0 pictures

Many H.264 decoders only have 4:2:0. `src/avc444` splits a 4:4:4 picture into two 4:2:0 pictures, and joins them again. It knows both
layouts that are in use, AVC444 and AVC444v2. MS-RDPEGFX defines them, with their colors, in its sections 3.3.8.3.1 to 3.3.8.3.3. This
crate has only the pixels: how the two pictures are encoded, stored or sent is for the application. The colors are exactly the ones of
the C functions, with the same rounding. `src/scalar/avc444.rs` follows the formulas for each sample, and the tests compare the fast
versions with it.

What the specification leaves open:

- The filter computes the one sample of each block that no view has, from the average in the main view. The result is
  limited to 0 to 255 before it is compared with the average. The computed sample is used from a difference of 30 on, as in the
  text of the specification. Its formula says more than 30.
- The average is rounded to the nearest value. The computed sample is then at most 2 away from the original one before compression,
  and it would be 3 with a rounding down.
- The main view has the average of U and V, and not the U and V of the average color as in `bgra_to_yuv420`. The filter needs it.
- The views have the coded size, which is a multiple of 16. With 1080 visible rows, the rows of V for the end of the picture are
  in the 8 rows that a decoder usually hides. The second layout has nothing there, so any even height is accepted for it.
- `Nv12` works as well as `Yuv420` to join, since browsers and hardware decoders give it.
- Around a frame that is smaller than the views, the last column and the last row are repeated.

`bgra_to_avc444_blocks` is for an encoder, which works on blocks of 16x16 pixels. In one pass over the rows, it converts the blocks
that the caller selects, and tells for each one which views have new samples and whether the main view alone would show other colors.
It writes only where something is new. `bgra_to_avc444_changes` gives the same views for a list of rectangles, but it goes through the
list for every 32 rows, which is slow for thousands of them.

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

To join the views of AVC444 at 3840x2160 takes 5 ms on one thread, half of which is the time to copy a picture of this size. So AVX2
would not gain much.

In WebAssembly with `simd128`, a 1920x1080 picture takes 1 ms from 4:2:0 to BGRA, 1.3 to 2 ms to join, and 1.5 ms to split. Without
`simd128`, this takes 4 to 10 times as long. The results are the same.

Run `cargo run --release -p xmf-color --example color_speed` to time it again.

## Tests

The C code has no tests for these functions. The new ones are:

- `tests/scalar_and_simd.rs`: the fast versions against the scalar ones, over sizes, strides,
  rectangles and colors. Two ignored tests try all 16 million colors, and take under a second
  with `cargo test --release -p xmf-color -- --include-ignored`.
- `tests/yuv444.rs`: the same for 4:4:4, and what it has in common with 4:2:0.
- `tests/regions.rs`: rectangles with all kinds of edges, alone and overlapping, against whole images.
- `tests/avc444.rs`: both layouts and all filters against the scalar versions, over sizes, strides and rectangles, what a picture
  keeps after both ways, and the place of some samples. An ignored test splits all 16 million colors.
- `tests/reference_dll.rs`: both functions against the C ones, including the bytes between rows.
  Needs `XMF_REFERENCE_LIBRARY` (path of `xmf.dll`), or `build-deps/reference/xmf.dll` in the
  repository. Also compares real frames if `XMF_SAMPLE_FRAMES` is a folder of 32-bit BMP files.
  Without a DLL, these tests are skipped.
