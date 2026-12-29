# Porting notes

This crate exports the C functions of `include/xpp`, and CMake builds it as the static library `xpp`. The algorithms are in
[`xmf-xpp`](../xmf-xpp/PORTING.md) and [`xmf-color`](../xmf-color/PORTING.md), which have no unsafe code and list where their
results differ from C. This file is about the C interface.

## Mapping

| C | Rust |
|---|---|
| `XppCompare.c`, `XppCopy.c`, `XppMath.c`, `XppPrimitive.c`, `simd/XppSimd.c` | `compare.rs`, `copy.rs`, `math.rs`, `primitive.rs`, `simd.rs` |
| `XppA710.c`, `XppAlpha.c`, `XppYCoCgR.c` | `color.rs` |
| `XppYCbCr.c` | The crate `xpp-ffi-ycbcr`, see "With `xmf`" |
| The versions in `simd` and `halide`, `XppGeneric.h` | none, there is a single version of each function |

## How images are read

The crate `xpp-ffi-rows` has almost all the pointers. It makes a slice of each row, just before it is used, and never one of the
whole image. This takes no measurable time, and what C accepts still works:

- rows that go up in memory, with a negative step. The `uint32_t` steps are converted to `int32_t`;
- a step of 0, or one shorter than a row, for example to repeat a row;
- planes that alternate in the same rows, for example Co and Cg side by side;
- other threads that use the memory between the rows.

Where the rows of an output overlap, or an input and an output do:

- `Xpp_Copy` copies each row like `memmove`, from the first one to the last one. `Xpp_Move` is for areas that overlap.
  C gave another result in some cases, such as a destination 1 to 39 bytes after the source.
- `Xpp_MultiplyAlpha` and `Xpp_UnmultiplyAlpha` work in place, and also if the rows overlap in another way.
- When two output planes share a row, both are computed apart, then copied one after the other.
- The other conversions must not write to their input, like in C.

## Invalid arguments

| Case | C | Rust |
|---|---|---|
| Null image, plane, array or rectangle | Stops the process, or success without doing anything for `Xpp_Copy` with Halide | `XppFailure` |
| 16-bit plane at an odd address, or with an odd step if it has several rows | Depends on the processor | `XppFailure` |
| Image that cannot fit in the address space | Undefined | `XppFailure` |
| Width or height of 0 | Success | Success, even with null pointers |
| Negative width or height in copy, move and comparisons | Success or undefined, depending on the version | Same as 0 |
| Divisor of 0 in `Xpp_DivC_16s_I` | Stops the process | `XppFailure` |
| Negative length in `Xpp_MulC_16s_I` and `Xpp_DivC_16s_I` | Undefined | `XppFailure` |

Nothing is written in case of failure, except that the comparisons clear their rectangle. As in C, the sizes and steps are
trusted: the library cannot know how long the memory is. A panic, which would be a bug, gives `XppFailure` too.

## Behavior kept

- `Xpp_Compare32` and `Xpp_Compare8` return 1 when the images differ, and 0 when they are equal, with an empty rectangle.
  Coordinates above 32767 lose their highest bits.
- `Xpp_Move` replaces a negative step by `4 * width`.
- `XppPrimitives_Init` clears the table, then fills the functions that the requested versions had in C. For example,
  `Compare32` is null with only `XPP_PRIMITIVES_HALIDE`. The functions are the same for all flags.
- `Xpp_SimdGet` returns `0xFFFFFFFF` until the first call of a function that used the table in C, then 1 on x86 and 2 on ARM,
  or 0 if the variable `SIMD_FORCENONE` is `1`. As in C, the value selects nothing.

## Differences

- `Xpp_RGBToYCbCr420_8u_P3AC4R` accepts negative steps. C added them as unsigned values.
- In C, `Xpp_Copy`, the comparisons and the YCoCg functions read the table of `XppPrimitives_Get` for each call, so a program
  could replace them. The Rust functions never read it. A program can still change the table for its own use.
- The object files of C asked the linker to export the functions, so a program or a DLL that contained `xpp.lib` exported the
  functions that it used. List them in a `.def` file if that is needed.
- `xpp.lib` also contained functions that are in no header: `*_generic`, `*_simd`, `*_halide`, `init_simd`, `get_simd`,
  `auto_simd`, `set_simd` and the Halide runtime. They are gone.

## Linking

`cmake --install` gives a complete library: a C program needs it, the headers, and the system libraries of Rust. The CMake
package adds these, and defines `XPP_STATIC`. Without this definition, the headers declare functions of a DLL on Windows, and
the program does not link. Programs that define `XPP_EXPORTS` instead, as the C library needed, still work.

`xpp.lib` works with all four Microsoft C runtimes. It names none, so the C code of the program chooses.

### With other Rust static libraries

Each Rust static library contains the Rust standard library. Measured with MSVC, in both orders of the libraries:

| Other library | Result |
|---|---|
| Built by the same version of Rust | Links and runs |
| Built by another version (1.74.0, 1.84.0 and 1.100.1 with 1.82.0) | Does not link: functions such as `__rdl_alloc` or `rust_eh_personality` are defined twice |

Do not hide these errors with `/FORCE` or `--allow-multiple-definition`. Instead, either:

- build all libraries with the same version of Rust, here the one of `rust-toolchain.toml`;
- or make one static library from a crate that depends on `xpp-ffi`, which is also a Rust library, and on the others;
- or put one of them in a DLL, as `xmf.dll` is. Its own copy of the Rust standard library is not visible from outside.

### With `xmf`

`xmf.dll` exports `Xpp_RGBToYCbCr420_8u_P3AC4R` and `Xpp_YCbCr420ToRGB_8u_P3AC4R` too, with the same results. A program that links
`xmf.lib` and `xpp.lib` takes them from the first one in the command line. This only works if the linker can leave out the
others: it takes whole object files, and Rust makes a single one for each crate. This is why these two functions are in a crate
of their own, and what they share with the others in a third one. With a single crate, the program did not link when `xmf.lib`
came first. The program in `tests/installed` checks both orders.

`xmf_ffi.lib`, the Rust part of `xmf.dll`, is not installed. It contains the same crate for these functions, and links with
`xpp.lib` in both orders if both are built by the same version of Rust.

## Speed

Measured through the C functions with `c_interface_speed`, on an Intel Core Ultra 9 285HX with 24 cores, in 3 runs or more on a
quiet computer. The ratios are Rust / C for the best time, then for the median of the medians.

| Function | Best times in ms, 1920x1200, Rust / C | 1280x720 | 1920x1080 | 1920x1200 | 3840x2160 |
|---|---|---|---|---|---|
| Copy | 0.29 / 0.28 | 0.69, 0.37 | 1.09, 0.37 | 1.04, 0.55 | 3.00, 2.26 |
| Move | 0.21 / 0.27 | 0.80, 0.80 | 1.01, 0.77 | 0.78, 0.76 | 0.79, 0.73 |
| Compare32 equal | 0.25 / 0.25 | 0.86, 1.00 | 0.96, 1.01 | 0.99, 1.02 | 1.10, 1.11 |
| Compare32 changed | 0.25 / 0.25 | 1.03, 1.03 | 1.04, 1.01 | 1.03, 1.07 | 1.13, 1.16 |
| Compare8 equal | 0.23 / 0.46 | 0.49, 0.67 | 0.54, 0.69 | 0.51, 0.63 | 0.66, 0.51 |
| Multiply alpha | 1.50 / 2.45 | 0.62, 0.59 | 0.61, 0.58 | 0.61, 0.57 | 0.62, 0.61 |
| Unmultiply alpha | 1.62 / 8.11 | 0.20, 0.21 | 0.20, 0.21 | 0.20, 0.21 | 0.21, 0.22 |
| BGRA to A710 | 0.61 / 1.76 | 0.31, 0.34 | 0.32, 0.32 | 0.35, 0.35 | 0.41, 0.49 |
| A710 to BGRA | 0.68 / 5.30 | 0.13, 0.13 | 0.13, 0.13 | 0.13, 0.13 | 0.14, 0.16 |
| BGRA to YCoCg | 0.60 / 0.87 | 0.35, 0.16 | 0.63, 0.44 | 0.69, 0.32 | 1.71, 1.30 |
| YCoCg to BGRA | 0.38 / 0.27 | 0.90, 0.32 | 1.31, 0.85 | 1.42, 0.92 | 3.50, 3.34 |
| BGRA to YCoCg 4:2:0 | 0.51 / 0.52 | 0.60, 0.23 | 0.96, 0.39 | 0.98, 0.48 | 2.46, 1.93 |
| YCoCg 4:2:0 to BGRA | 0.31 / 0.26 | 0.71, 0.36 | 1.12, 0.55 | 1.17, 0.91 | 2.19, 2.33 |
| BGRA to YCbCr 4:2:0 | 0.69 / 2.16 | 0.32, 0.32 | 0.32, 0.32 | 0.32, 0.31 | 0.43, 0.43 |
| YCbCr 4:2:0 to BGRA | 0.93 / 3.20 | 0.29, 0.29 | 0.30, 0.28 | 0.29, 0.28 | 0.28, 0.27 |
| Multiply values | 0.08 / 0.55 | 0.10, 0.18 | 0.14, 0.15 | 0.14, 0.15 | 0.18, 0.18 |
| Divide values | 2.70 / 2.70 | 1.05, 1.00 | 1.00, 1.00 | 1.00, 1.00 | 1.00, 1.00 |

The same with `cold`, when the images are not in the caches, for the functions with the highest ratios:

| Function | 1920x1080 | 1920x1200 | 3840x2160 |
|---|---|---|---|
| Copy | 1.05, 0.84 | 0.81, 0.67 | 2.51, 2.42 |
| Move | 0.78, 0.80 | 0.75, 0.77 | 0.87, 1.06 |
| Compare32 equal | 1.12, 1.14 | 1.09, 1.13 | 1.11, 1.05 |
| BGRA to YCoCg | 0.54, 0.44 | 0.69, 0.47 | 1.30, 1.19 |
| YCoCg to BGRA | 1.16, 1.27 | 1.30, 1.25 | 2.30, 2.66 |
| BGRA to YCoCg 4:2:0 | 1.02, 0.69 | 1.01, 0.73 | 1.98, 1.81 |
| YCoCg 4:2:0 to BGRA | 0.93, 0.85 | 0.84, 0.76 | 2.09, 2.01 |

The limit is 1.5 times the time of C on a typical frame.

- **Up to 1920x1200, only YCoCg to BGRA is sometimes above it.** It is close to the limit, and changes from one series of runs to
  another. This is the range of the ratios of the best times, over the runs above and later ones:

  | Images | 1920x1080 | 1920x1200 |
  |---|---|---|
  | In the caches | 1.23 to 1.48 | 1.33 to 1.74 |
  | Not in the caches | 1.16 to 1.90 | 1.30 to 2.05 |

  The median was 1.5 to 1.9 times the one of C in a few runs while other programs used the processor. All the other functions
  are below 1.3 for the best times.
- **At 3840x2160, five functions are above it**: copy, YCoCg to BGRA, both conversions of YCoCg 4:2:0, and BGRA to YCoCg for its best
  time. They take 1.2 to 3.2 ms per image.

These five are those that Halide runs on several threads, and Rust uses one. At this size the images do not fit in the caches, so the
memory limits a single core. With one thread for Halide, Rust is faster, see the notes of `xmf-xpp`. The medians of C are often twice
its best times on a quiet computer, because its threads must wake up: the best times are the safer comparison. To
be as fast at this size, the library would probably need threads too.

## Tests

- `tests/c_interface.rs`: invalid arguments, places and layouts of images, tables.
- `tests/simd.rs`: the value of the `Xpp_Simd` functions.
- `tests/reference.rs`: all functions against the C library, called with the same addresses on copies of the same memory. All
  of the memory is compared, so writes outside of the images are found too. Ignored by default. Run them with
  `cargo test --release -p xpp-ffi -- --include-ignored`, and `XPP_REFERENCE_LIBRARY` set to a DLL made from the C library.
  The notes of `xmf-xpp` tell how to make it.
- `tests/installed`: a C program that links the installed library, see its `CMakeLists.txt`.
- `cargo run --release -p xpp-ffi --example c_interface_speed`: the measurements above.
