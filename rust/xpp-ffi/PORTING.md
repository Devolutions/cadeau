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

## Large images

`Xpp_Copy` and the four YCoCg conversions work in another way for large images, in `src/large.rs` and `src/uncached.rs`:

- **From 2 million pixels, up to 4 threads share the rows**, and never more than the available cores. The caller is one of them. The
  others start and end during the call: there is no pool. If one cannot start, the rest do its work. For smaller images, no
  thread ever starts.
- **From 8 million pixels, x86 processors write without going through the caches**, with non-temporal instructions. BGRA to YCoCg
  4:2:0 does not, because it gains nothing. Each row is made in a small buffer, then copied, and each thread ends with a fence.

Both need outputs whose rows overlap nothing, neither each other nor an input. Otherwise one thread does all the rows in
order, with ordinary writes. The check looks at the memory from the first to the last byte of each image, so planes that alternate
in the same rows also use one thread.

The result is the same in all cases. The limits are constants, and there is no setting. `DllMain` must not call these functions
with large images: it would wait for threads that cannot start before it returns.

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

### Functions with threads for large images

These are the five that Halide runs on several threads, on all the cores. Built with Rust 1.84.0. When the images are in the
caches, if they fit:

| Function | Best times in ms, 3840x2160, Rust / C | 1280x720 | 1920x1080 | 2560x1440 | 3840x2160 |
|---|---|---|---|---|---|
| Copy | 0.71 / 0.59 | 0.77, 0.61 | 0.59, 0.63 | 0.72, 0.77 | 1.20, 1.26 |
| BGRA to YCoCg | 1.04 / 1.70 | 0.36, 0.44 | 0.31, 0.33 | 0.40, 0.46 | 0.62, 0.68 |
| YCoCg to BGRA | 1.06 / 0.71 | 0.78, 0.76 | 0.79, 0.87 | 1.06, 1.27 | 1.50, 1.42 |
| BGRA to YCoCg 4:2:0 | 0.99 / 1.14 | 0.59, 0.53 | 0.43, 0.44 | 0.53, 0.54 | 0.87, 0.88 |
| YCoCg 4:2:0 to BGRA | 0.59 / 0.59 | 0.81, 0.68 | 0.70, 0.78 | 0.73, 0.77 | 1.00, 1.03 |

With `cold`, when they are not in the caches:

| Function | 1280x720 | 1920x1080 | 2560x1440 | 3840x2160 |
|---|---|---|---|---|
| Copy | 0.73, 0.59 | 0.78, 0.85 | 1.19, 1.31 | 1.30, 1.26 |
| BGRA to YCoCg | 0.45, 0.46 | 0.46, 0.44 | 0.58, 0.70 | 0.77, 0.76 |
| YCoCg to BGRA | 1.18, 0.98 | 1.08, 1.14 | 1.31, 1.52 | 1.29, 1.27 |
| BGRA to YCoCg 4:2:0 | 0.76, 0.55 | 0.61, 0.57 | 0.69, 0.71 | 1.02, 0.91 |
| YCoCg 4:2:0 to BGRA | 0.59, 0.56 | 0.70, 0.81 | 0.75, 1.04 | 1.24, 1.06 |

With `read`, for the call and then one read of the whole result by the same thread:

| Function | 1280x720 | 1920x1080 | 2560x1440 | 3840x2160 |
|---|---|---|---|---|
| Copy | 0.78, 0.67 | 0.81, 0.74 | 0.93, 0.88 | 0.79, 1.08 |
| BGRA to YCoCg | 0.63, 0.55 | 0.58, 0.60 | 0.68, 0.73 | 0.86, 0.97 |
| YCoCg to BGRA | 0.83, 0.78 | 0.83, 0.71 | 1.00, 0.91 | 0.99, 1.04 |
| BGRA to YCoCg 4:2:0 | 0.64, 0.54 | 0.57, 0.58 | 0.64, 0.66 | 0.92, 0.86 |
| YCoCg 4:2:0 to BGRA | 0.83, 0.71 | 0.79, 0.73 | 0.77, 0.73 | 0.95, 1.04 |

- **Up to 1920x1080, only YCoCg to BGRA is above C**, and only when the images are not in the caches.
- **At 2560x1440, YCoCg to BGRA is above C**, and so is copy when the images are not in the caches.
  The others are at most at 1.04.
- **At 3840x2160, copy takes 1.2 to 1.3 times the time of C, and YCoCg to BGRA 1.3 to 1.5 times.** The others are at most at 1.06,
  except for the best time of YCoCg 4:2:0 to BGRA when the images are not in the caches. With one thread, the best times of the
  five were at 1.7 to 3.5 in the caches. With the read of the result, all are between 0.79 and 1.08.

The rest of the difference probably comes from the number of threads: Halide uses more cores, and their caches.

The limits come from these observations:

- At 1280x720, one thread is already faster than C for most of these cases, so there is little to gain from others.
- Writes that do not use the caches make the call faster from 2560x1440, but at this size the median of the call and the read took
  1.2 to 1.4 times as long, because the result must come back from the memory. So they start at a higher limit.
- At 3840x2160, they make the call faster for copy and both conversions of 16-bit YCoCg. With the read, the best times are about 10%
  lower. The median is lower for BGRA to YCoCg, and about the same for the two others.
- YCoCg 4:2:0 to BGRA gains less at this size. The call is about 20% faster when the images are not in the caches, and 5 to 10% slower
  when they are. The median with the read is about 8% higher.

### Other functions

These always use one thread, also in C. They were measured with Rust 1.82.0.

| Function | Best times in ms, 1920x1200, Rust / C | 1280x720 | 1920x1080 | 1920x1200 | 3840x2160 |
|---|---|---|---|---|---|
| Move | 0.21 / 0.27 | 0.80, 0.80 | 1.01, 0.77 | 0.78, 0.76 | 0.79, 0.73 |
| Compare32 equal | 0.25 / 0.25 | 0.86, 1.00 | 0.96, 1.01 | 0.99, 1.02 | 1.10, 1.11 |
| Compare32 changed | 0.25 / 0.25 | 1.03, 1.03 | 1.04, 1.01 | 1.03, 1.07 | 1.13, 1.16 |
| Compare8 equal | 0.23 / 0.46 | 0.49, 0.67 | 0.54, 0.69 | 0.51, 0.63 | 0.66, 0.51 |
| Multiply alpha | 1.50 / 2.45 | 0.62, 0.59 | 0.61, 0.58 | 0.61, 0.57 | 0.62, 0.61 |
| Unmultiply alpha | 1.62 / 8.11 | 0.20, 0.21 | 0.20, 0.21 | 0.20, 0.21 | 0.21, 0.22 |
| BGRA to A710 | 0.61 / 1.76 | 0.31, 0.34 | 0.32, 0.32 | 0.35, 0.35 | 0.41, 0.49 |
| A710 to BGRA | 0.68 / 5.30 | 0.13, 0.13 | 0.13, 0.13 | 0.13, 0.13 | 0.14, 0.16 |
| BGRA to YCbCr 4:2:0 | 0.69 / 2.16 | 0.32, 0.32 | 0.32, 0.32 | 0.32, 0.31 | 0.43, 0.43 |
| YCbCr 4:2:0 to BGRA | 0.93 / 3.20 | 0.29, 0.29 | 0.30, 0.28 | 0.29, 0.28 | 0.28, 0.27 |
| Multiply values | 0.08 / 0.55 | 0.10, 0.18 | 0.14, 0.15 | 0.14, 0.15 | 0.18, 0.18 |
| Divide values | 2.70 / 2.70 | 1.05, 1.00 | 1.00, 1.00 | 1.00, 1.00 | 1.00, 1.00 |

The same with `cold`, for the functions with the highest ratios:

| Function | 1920x1080 | 1920x1200 | 3840x2160 |
|---|---|---|---|
| Move | 0.78, 0.80 | 0.75, 0.77 | 0.87, 1.06 |
| Compare32 equal | 1.12, 1.14 | 1.09, 1.13 | 1.11, 1.05 |

## Tests

- `tests/c_interface.rs`: invalid arguments, places and layouts of images, tables.
- `tests/large_images.rs`: the functions that use threads, above the limits and with several layouts, against the same functions
  called for two rows at a time.
- `src/large.rs`: whether rows overlap, for random layouts, against a comparison of all their bytes. The steps are positive,
  negative, null, or shorter than a row, and the planes alternate.
- `src/uncached.rs`: writes at all alignments.
- `tests/simd.rs`: the value of the `Xpp_Simd` functions.
- `tests/reference.rs`: all functions against the C library, called with the same addresses on copies of the same memory. All
  of the memory is compared, so writes outside of the images are found too. Ignored by default. Run them with
  `cargo test --release -p xpp-ffi -- --include-ignored`, and `XPP_REFERENCE_LIBRARY` set to a DLL made from the C library.
  The notes of `xmf-xpp` tell how to make it.
- `tests/installed`: a C program that links the installed library, see its `CMakeLists.txt`.
- `cargo run --release -p xpp-ffi --example c_interface_speed`: the measurements above.
