# Porting notes

Replaces all of `libxpp`: the generic C code, `libxpp/simd` and `libxpp/halide`.

## API

| C | Rust | Version that C uses on x64 |
|---|---|---|
| `Xpp_Compare32` | `compare32` | SSE2 |
| `Xpp_Compare8` | `compare8` | SSE2 |
| `Xpp_Copy` | `copy_rect` | Halide |
| `Xpp_Move` | `move_rect` | SSE2 |
| `Xpp_RGBToYCoCgR_16s_P3AC4R` | `bgra_to_ycocg` | Halide |
| `Xpp_YCoCgRToRGB_16s_P3AC4R` | `ycocg_to_bgra` | Halide |
| `Xpp_RGBToYCoCgR420_8u_P3AC4R` | `bgra_to_ycocg420` | Halide |
| `Xpp_YCoCgR420ToRGB_8u_P3AC4R` | `ycocg420_to_bgra` | Halide |
| `Xpp_RGBToA710_16s_P3AC4R` | `bgra_to_a710` | generic, the only one |
| `Xpp_A710ToRGB_16s_P3AC4R` | `a710_to_bgra` | generic, the only one |
| `Xpp_MultiplyAlpha` | `multiply_alpha`, `multiply_alpha_in_place` | generic, the only one |
| `Xpp_UnmultiplyAlpha` | `unmultiply_alpha`, `unmultiply_alpha_in_place` | generic, the only one |
| `Xpp_MulC_16s_I`, `Xpp_DivC_16s_I` | `mul_c`, `div_c` | generic, the only one |
| `Xpp_RGBToYCbCr420_8u_P3AC4R`, `Xpp_YCbCr420ToRGB_8u_P3AC4R` | `ycbcr`, which is the `xmf-color` crate | generic, the only one |
| `XppPrimitives_Init`, `XppPrimitives_Get` | none, see below | |
| `Xpp_SimdInit`, `Xpp_SimdGet`, `Xpp_SimdAuto`, `Xpp_SimdSet` | none, see below | |

`XppPrimitives_Get` fills its table once: generic first, then SIMD, then Halide, each replacing the previous one where it
exists. The processor is not taken into account: the value of `Xpp_SimdSet`, or the variable `SIMD_FORCENONE`, is stored
but selects nothing. Without Halide, the SIMD versions are used, and the generic ones for 16-bit YCoCg. Rust has a single
version of each function, so it has no table.

`Xpp_Compare32_halide` and `Xpp_Compare8_halide` are never used and do not work. The `Downscale2x` and `Scale` generators
have no C function. They are not ported.

## Where the C versions differ

| Case | C | Rust |
|---|---|---|
| `Compare32`, width not a multiple of 4 and `width % 16 > 4` | SSE2 ignores the last 1 to 3 columns, generic does not | Compares all columns |
| `Copy` with a negative step | Halide flips, SSE2 and generic use `4 * width` instead | Flips |
| `Copy` with a step that is not a multiple of 4 | Halide rounds it down | Uses it as it is |
| `Copy` between areas that overlap | Depends on the version and the threads | Not possible with slices, use `move_rect` |
| `Move` with a negative step | All use `4 * width` instead | Rows go up in memory |
| BGRA to YCoCg 4:2:0, odd sizes | Halide writes all of Y, SSE2 and generic skip the last column or row | Writes all of Y |
| YCoCg 4:2:0 to BGRA, odd sizes | Halide stops the process, SSE2 and generic skip the last column or row | Skips it: these pixels are not written |
| 16-bit YCoCg to BGRA, values out of range | Halide wraps around (white can become black), generic clamps | Clamps |
| Planes whose rows go up | Halide stops the process for 16-bit planes, SSE2 and generic access wrong addresses for 4:2:0 | Supported |

## Other differences

- `Xpp_UnmultiplyAlpha` divides by zero, which stops the process, for each transparent pixel. Rust gives 0.
- `Xpp_DivC_16s_I` does the same for a divisor of 0. Rust takes a `NonZeroI16`.
- `Xpp_Compare32_generic` writes out of bounds above 16384 rows.
- Rectangles use `usize`. `XppRect` is in 16 bits, and C cuts off larger values.
- Short buffers, sizes that overflow and strides shorter than a row give an error, and nothing is written. C trusts its
  arguments.

## Preserved quirks

- The rectangle of `compare8` is not cut at the edges of the image, unlike the one of `compare32`.
- `unmultiply_alpha` wraps around when a color is above its alpha.
- `mul_c` wraps around, and -32768 divided by -1 is -32768.
- The C names say RGB, but the bytes are in B, G, R, A order. The conversions ignore the alpha of their input, and write
  255. Copy, move and the functions about alpha keep it, and `compare32` compares it.

## Exposing the C functions

- A step can be negative, also in the `uint32_t` parameters, where it must be converted to `int32_t` first. The slice then
  starts at the last row: `data - (height - 1) * |step|`, with a `start` of `(height - 1) * |step|`.
- The YCbCr functions cannot take rows that go up, because the stride of `xmf_color::Plane` is a `usize`.
  `Xpp_YCbCr420ToRGB_8u_P3AC4R` accepts negative steps for all planes, so its replacement needs a change in `xmf-color`, or
  copies of these images in the usual order. `Xpp_RGBToYCbCr420_8u_P3AC4R` adds its steps as unsigned values, so it cannot
  use them on 64-bit processors.
- 16-bit planes have a stride in elements. Return `XppFailure` for an odd step or a pointer that is not aligned.
- `Xpp_Copy` and `Xpp_Move` take coordinates. Add them to the pointer or to the start of the rectangle. For the same results
  as C, replace a negative step of `Xpp_Move` by `4 * width`.
- `Xpp_Copy` with areas that overlap, which includes different rows of the same image, must not create a `&mut` slice over
  the source. Call `move_rect` when the steps are equal, or copy to a temporary buffer.
- `Xpp_MultiplyAlpha` and `Xpp_UnmultiplyAlpha` with `pSrc == pDst` must call the `_in_place` functions.
- Three planes that alternate in the same rows of one buffer, for example Co and Cg side by side, cannot be given as three
  `&mut` slices. C accepts them.
- `Xpp_Compare32` and `Xpp_Compare8` return 1 with a rectangle, or 0 with an empty one. XPP has no error value for them
  other than -1, `XppFailure`.
- `XppPrimitives_Init` returns `false` for a null pointer. Otherwise it calls `Xpp_SimdInit`, clears the 8 pointers and returns `true` if a bit
  of `XPP_PRIMITIVES_ALL` is set. The same functions can be used for all flags. C leaves the pointers that a version does
  not have at null: both 16-bit YCoCg functions for SIMD, and `Compare32`, `Compare8` and `Move` for Halide.
- The four `Xpp_Simd` functions need one atomic `u32`, which starts at `0xFFFFFFFF`. `Init` detects the value if it is
  still that one: 1 on x86, 2 on ARM, 0 if `SIMD_FORCENONE` is `1`. `Get` returns it, `Set` replaces it and `Auto`
  detects it again. The functions that go through the table call `XppPrimitives_Init` the first time, so `Get` returns
  `0xFFFFFFFF` before any call, and 1 after one `Xpp_Copy`.

## Speed

Times in ms for 1920x1200 pixels, on an Intel Core Ultra 9 285HX with 24 cores. `compare_speed` ran 2 to 4 times for each
function, while other programs used less than 40% of the processor. The table has the best time, the median of the
medians, and Rust / C for both. For the comparisons, the name is the place of the differences. Halide uses several threads
for copy, YCoCg and YCoCg 4:2:0. Rust uses one.

| Function | Rust best | Rust median | C best | C median | Rust / C: best, median |
|---|---|---|---|---|---|
| Copy | 0.32 | 0.41 | 0.29 | 0.39 | 1.08, 1.05 |
| Move up by 8 rows | 0.21 | 0.24 | 0.29 | 0.33 | 0.74, 0.73 |
| Move down by 8 rows | 0.23 | 0.25 | 0.30 | 0.33 | 0.76, 0.78 |
| Multiply alpha | 1.48 | 1.72 | 2.51 | 2.88 | 0.59, 0.60 |
| Unmultiply alpha | 1.70 | 1.94 | 8.27 | 8.96 | 0.21, 0.22 |
| Compare32, equal images | 0.34 | 0.39 | 0.33 | 0.39 | 1.03, 1.01 |
| Compare32, first and last rows | 0.36 | 0.42 | 0.32 | 0.39 | 1.11, 1.07 |
| Compare32, column 0 | 0.35 | 0.41 | 0.35 | 0.41 | 1.02, 1.01 |
| Compare32, column 960 | 0.30 | 0.41 | 0.30 | 0.39 | 1.02, 1.05 |
| Compare32, column 1919 | 0.28 | 0.38 | 0.27 | 0.37 | 1.02, 1.03 |
| Compare32, columns 0 to 99 | 0.33 | 0.48 | 0.31 | 0.46 | 1.04, 1.03 |
| Compare32, left half | 0.19 | 0.27 | 0.17 | 0.24 | 1.12, 1.13 |
| Compare32, 800x600 window | 0.26 | 0.38 | 0.25 | 0.34 | 1.05, 1.12 |
| Compare32, everything | 0.003 | 0.004 | 0.010 | 0.015 | 0.30, 0.27 |
| Compare8, equal images | 0.32 | 0.41 | 0.53 | 0.68 | 0.61, 0.60 |
| Compare8, first and last rows | 0.36 | 0.47 | 0.52 | 0.64 | 0.68, 0.74 |
| Compare8, column 0 | 0.35 | 0.45 | 0.53 | 0.70 | 0.66, 0.64 |
| Compare8, column 960 | 0.35 | 0.42 | 0.48 | 0.69 | 0.73, 0.60 |
| Compare8, column 1919 | 0.36 | 0.44 | 0.55 | 0.75 | 0.64, 0.59 |
| Compare8, columns 0 to 99 | 0.38 | 0.42 | 0.58 | 0.77 | 0.65, 0.54 |
| Compare8, left half | 0.23 | 0.29 | 0.90 | 1.11 | 0.26, 0.26 |
| Compare8, 800x600 window | 0.31 | 0.37 | 0.67 | 0.89 | 0.46, 0.41 |
| Compare8, everything | 0.004 | 0.004 | 1.23 | 1.47 | under 0.01, under 0.01 |
| BGRA to YCoCg | 0.59 | 0.80 | 0.87 | 1.06 | 0.67, 0.76 |
| YCoCg to BGRA | 0.46 | 0.69 | 0.32 | 0.40 | 1.41, 1.74 |
| BGRA to YCoCg 4:2:0 | 0.61 | 0.71 | 0.60 | 0.70 | 1.02, 1.01 |
| YCoCg 4:2:0 to BGRA | 0.32 | 0.41 | 0.30 | 0.37 | 1.05, 1.11 |
| BGRA to A710 | 0.69 | 0.87 | 1.93 | 2.23 | 0.36, 0.39 |
| A710 to BGRA | 0.74 | 0.89 | 2.51 | 2.91 | 0.29, 0.31 |
| `mul_c`, 4.6 million values | 0.24 | 0.50 | 1.16 | 1.45 | 0.21, 0.34 |
| `div_c`, 4.6 million values | 5.52 | 5.75 | 5.51 | 5.77 | 1.00, 1.00 |

YCoCg to BGRA is the only function above 1.5 times the time of C, and only in some runs: 1.4 to 1.9 for the medians on this
quiet computer, and up to 2.5 on a busy one. The difference is the threads of Halide. With `HL_NUM_THREADS=1`, in 1 to 3 runs:

| Function | Rust best | Rust median | C best | C median | Rust / C: best, median |
|---|---|---|---|---|---|
| Copy | 0.37 | 0.43 | 0.39 | 0.46 | 0.95, 0.93 |
| BGRA to YCoCg | 0.60 | 0.77 | 3.06 | 3.35 | 0.20, 0.23 |
| YCoCg to BGRA | 0.51 | 0.69 | 1.77 | 1.93 | 0.29, 0.35 |
| BGRA to YCoCg 4:2:0 | 0.57 | 0.71 | 2.90 | 3.34 | 0.20, 0.21 |
| YCoCg 4:2:0 to BGRA | 0.33 | 0.43 | 1.80 | 1.93 | 0.18, 0.22 |

In the cache of the processor, YCoCg to BGRA takes 0.34 ms for the same number of pixels: the rest is the time to reach 23
MB of memory. Reading the next row ahead, or writing to a small buffer first, did not make it faster.

The comparisons read each byte at most about once, wherever the differences are.

The conversions use the `wide` crate, like `xmf-color`. The loops keep whole blocks apart from the last one of each row:
with a single loop, the compiler goes through memory for each block, and the conversions to BGRA take twice the time.

## Tests

- `tests/scalar.rs`: all functions against plain versions, over sizes, paddings, directions, overlaps, extreme values and
  random arguments. Two ignored tests try all 16 million inputs, and take about a second with
  `cargo test --release -p xmf-xpp --test scalar -- --include-ignored`.
- `tests/reference_library.rs`: all functions against each C version, including the bytes between rows, except YCbCr,
  which has its own tests in `xmf-color`. These tests are ignored by default. Run them with
  `cargo test --release -p xmf-xpp -- --include-ignored`, and `XPP_REFERENCE_LIBRARY` set to the path of a DLL. They fail
  without it.
- `cargo run --release -p xmf-xpp --example compare_speed`: the measurements above.

`xpp.lib` is a static library. To make a DLL that exports all versions, list the names of the functions in a `.def` file,
one per line after `EXPORTS`, and link in a Visual Studio x64 prompt:

```text
link /DLL /OUT:xppref.dll /DEF:xppref.def xpp.lib legacy_stdio_definitions.lib user32.lib
```

Not tested: 32-bit and ARM processors, the NEON code, and versions of `libxpp` that were not built by MSVC. The code only
supports little-endian processors.
