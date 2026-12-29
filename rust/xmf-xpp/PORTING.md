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
| Planes whose rows go up | Some versions do not support them | Supported |

## Other differences

- `Xpp_UnmultiplyAlpha` divides by zero, which stops the process, for each transparent pixel. Rust gives 0.
- `Xpp_DivC_16s_I` does the same for a divisor of 0. Rust takes a `NonZeroI16`.
- Rectangles use `usize`. `XppRect` is in 16 bits, and C cuts off larger values.
- Short buffers, sizes that overflow and strides shorter than a row give an error, and nothing is written.

## Preserved quirks

- The rectangle of `compare8` is not cut at the edges of the image, unlike the one of `compare32`.
- `unmultiply_alpha` wraps around when a color is above its alpha.
- `mul_c` wraps around, and -32768 divided by -1 is -32768.
- The C names say RGB, but the bytes are in B, G, R, A order. The conversions ignore the alpha of their input, and write
  255. Copy, move and the functions about alpha keep it, and `compare32` compares it.

## C functions

`xpp-ffi` exports the C functions of `include/xpp`, and builds the static library. Its `PORTING.md` tells what it does with
negative steps, areas that overlap, invalid arguments and the tables of functions.

The functions in `rows` are for it: each row is a slice, so the images can have any layout. They also cost less than those for
whole planes when the image is small, because they check less.

## Speed

The notes of [`xpp-ffi`](../xpp-ffi/PORTING.md) compare each function with C for 12 sizes, from one pixel to 7680x4320, and tell where C is
faster. `cargo run --release -p xmf-xpp --example compare_speed` does the same for the functions of this crate, which always use one
thread.

The comparisons read each byte at most about once, wherever the differences are.

The conversions use the `wide` crate, like `xmf-color`. The loops keep whole blocks apart from the last one of each row:
with a single loop, the compiler goes through memory for each block, and the conversions to BGRA take twice the time.

### How the loops are written

- **Division**: `div_c` multiplies by the inverse of the divisor, in 16 bits, and shifts when it is a power of 2. An ignored test
  checks all pairs of a value and a divisor.
- **Comparisons**: the first loop only looks for a row that differs, 256 bytes at a time. The search for the columns starts
  at that row, and skips what is between the edges found so far. Rows of less than 16 bytes and of up to 64 bytes have their own loops.
- **End of a row**: the last block of a conversion ends with the row, so it does some pixels twice. In-place functions and rows
  shorter than a block copy the rest to a block of its own. Fewer than 4 pixels are converted one at a time.
- **Copies of a constant size**: the compiler calls `memcpy` for short rests of variable size, which took more time than the conversion of
  a small image. They are split into parts whose sizes are constants.
- **Calls**: a function or a closure used at two places of a loop is often not inlined, and then its vectors go through memory. `map`
  on an array did the same. This doubled the time of YCoCg to BGRA, so the blocks are functions with `#[inline(always)]`.

## Tests

- `tests/scalar.rs`: all functions against plain versions, over sizes, paddings, directions, overlaps, extreme values and
  random arguments. Two ignored tests try all 16 million inputs, and take about a second with
  `cargo test --release -p xmf-xpp --test scalar -- --include-ignored`.
- `tests/reference_library.rs`: all functions against each C version, including the bytes between rows, except YCbCr,
  which has its own tests in `xmf-color`. These tests are ignored by default. Run them with
  `cargo test --release -p xmf-xpp -- --include-ignored`, and `XPP_REFERENCE_LIBRARY` set to the path of a DLL. They fail
  without it.
- `cargo run --release -p xmf-xpp --example compare_speed`: the measurements above.

The C code is no longer in the repository. For the DLL with its functions, build commit `c1a2a62`, whose README tells how, with
Halide:

```powershell
git worktree add ../cadeau-c c1a2a62
```

Its `xpp.lib` is a static library. To make a DLL that exports all versions, list the names of the functions in a `.def` file,
one per line after `EXPORTS`, and link in a Visual Studio x64 prompt:

```text
link /DLL /OUT:xppref.dll /DEF:xppref.def xpp.lib legacy_stdio_definitions.lib user32.lib
```

Not tested: 32-bit and ARM processors, the NEON code, and versions of `libxpp` that were not built by MSVC. The code only
supports little-endian processors.
