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
| The thread pool of Halide | `pool.rs` and `threads.rs` |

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

`Xpp_Copy`, `Xpp_Compare32` and the four YCoCg conversions work in another way for large images, in `src/large.rs` and
`src/uncached.rs`:

- **From 250,000 pixels, several threads share the rows**, see "Threads". For smaller images, no thread ever starts.
- **From 8 million pixels, x86 processors write without going through the caches**, with non-temporal instructions. BGRA to YCoCg
  4:2:0 does not, because it gains nothing. Each row is made in a small buffer, then copied, and each thread ends with a fence.
- **YCoCg to BGRA and `Xpp_Compare32` from 250,000 pixels, and `Xpp_Copy` from 8 million, load their input in advance** on x86, with
  prefetch instructions, for 256 bytes or pixels at a time. YCoCg 4:2:0 to BGRA gains nothing up to 3840x2160. It was not tried for the conversions from BGRA, which are already faster than C.

The first two need outputs whose rows overlap nothing, neither each other nor an input. Otherwise one thread does all the rows in
order, with ordinary writes. The check looks at the memory from the first to the last byte of each image, so planes that alternate
in the same rows also use one thread.

`Xpp_Compare32` writes nothing. It first compares the top and the bottom of the images, 1/32 of the
rows each, on the thread of the caller. When everything changed, this gives the result, in less time than it takes to start a
thread. The threads then share the rest, and the result is the smallest rectangle that contains those of all parts. The parts
start at a multiple of 16 rows, so that they have the same tiles as the whole image.

The result is the same in all cases.

## Threads

The C library used the thread pool of Halide for `Xpp_Copy` and the YCoCg conversions: one thread per core, from the first call for
an image of any size, until the end of the process. Here, `src/pool.rs` has a pool too, for these functions and `Xpp_Compare32`:

- A call uses one thread for each 100,000 pixels, up to 8 or the number of cores. The caller is one of them.
- The others start when a call first needs them. Then they stay alive, and sleep between the calls. All callers share them.
- A call never waits for a thread that has not taken a part of its work. If the others are busy, or cannot start, the caller does
  everything. So it also works in `DllMain`, where no thread can start.

There are two settings, for the whole process, in `xpp/threads.h`:

| | Function | Environment, read at the first use |
|---|---|---|
| Only the thread of the caller | `Xpp_ThreadsSet(1)` | `XPP_THREADS=1` |
| Up to `n` threads, at most 256 | `Xpp_ThreadsSet(n)` | `XPP_THREADS=n` |
| No pool | `Xpp_ThreadPoolSet(false)` | `XPP_THREAD_POOL=0` |

Without the pool, each call from 2 million pixels starts its threads and ends them, up to 4 if `XPP_THREADS` is not set. Smaller
images only use the caller, because starting threads takes too long. `HL_NUM_THREADS`, the variable of Halide, has no effect.

`Xpp_ThreadPoolSet(false)` also ends the threads of the pool. This matters for a DLL that contains `xpp.lib`:

- On Windows, the threads keep the DLL in memory, so unloading it has no effect until they end. In C, it never returned.
- On other systems, they must end before `dlclose`.
- `DllMain` must not call it: it waits for threads that cannot end before `DllMain` returns.

After `fork`, the new process does not have the threads, so its calls only use the caller. It must not call `Xpp_ThreadPoolSet(false)`.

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
  `auto_simd`, `set_simd` and the Halide runtime. They are gone. `xpp/threads.h` replaces `halide_set_num_threads`.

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

Measured through the C functions with `c_interface_speed`, on an Intel Core Ultra 9 285HX with 24 cores, Windows 11 and Rust 1.84.0.
The numbers are the time of Rust divided by the time of C, so 1.00 is the same and less is faster. Each one is the median of 3 separate
runs. The images are aligned, without padding, and in the caches if they fit. The comparisons have one changed pixel, except
"equal" and "all pixels". The math functions have as many values as the image has pixels.

Best times:

| Function | 1x1 | 16x16 | 64x64 | 100x37 | 320x200 | 640x480 | 1280x720 | 1920x1080 | 1920x1200 | 2560x1440 | 3840x2160 | 7680x4320 |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| Copy | 0.14 | 0.13 | 0.01 | 0.01 | 0.07 | 0.07 | 0.11 | 0.18 | 0.20 | 0.23 | 0.71 | 0.68 |
| Move up | 1.13 | 1.18 | 1.22 | 1.00 | 0.98 | 0.91 | 0.79 | 0.78 | 0.77 | 0.88 | 0.98 | 1.04 |
| Move down | 1.12 | 1.27 | 1.23 | 1.01 | 0.98 | 0.91 | 0.78 | 0.78 | 0.81 | 0.86 | 1.08 | 1.19 |
| Move right |  | 0.53 | 1.06 | 0.86 | 0.91 | 1.00 | 1.00 | 0.95 | 1.02 | 1.01 | 0.96 | 1.07 |
| Compare32 equal | 1.33 | 0.84 | 0.76 | 0.86 | 0.68 | 0.54 | 0.27 | 0.25 | 0.24 | 0.23 | 0.27 | 0.41 |
| Compare32 first pixel | 0.81 | 0.92 | 0.92 | 0.97 | 0.85 | 0.54 | 0.27 | 0.26 | 0.24 | 0.24 | 0.27 | 0.41 |
| Compare32 middle pixel | 0.81 | 0.97 | 1.02 | 1.09 | 0.78 | 0.55 | 0.27 | 0.25 | 0.25 | 0.23 | 0.26 | 0.41 |
| Compare32 last pixel | 0.81 | 0.84 | 0.79 | 0.93 | 0.69 | 0.54 | 0.26 | 0.26 | 0.25 | 0.23 | 0.27 | 0.42 |
| Compare32 all pixels | 0.81 | 0.92 | 0.88 | 0.76 | 0.07 | 0.04 | 0.01 | 0.01 | 0.01 | 0.00 | 0.00 | 0.00 |
| Compare8 equal | 1.59 | 0.27 | 0.14 | 0.20 | 0.32 | 0.31 | 0.62 | 0.53 | 0.54 | 0.48 | 0.51 | 0.57 |
| Compare8 first pixel | 0.97 | 0.48 | 0.15 | 0.21 | 0.40 | 0.35 | 0.58 | 0.58 | 0.67 | 0.47 | 0.58 | 0.58 |
| Compare8 middle pixel | 0.97 | 0.43 | 0.17 | 0.20 | 0.33 | 0.33 | 0.55 | 0.64 | 0.55 | 0.49 | 0.56 | 0.55 |
| Compare8 last pixel | 1.00 | 0.37 | 0.16 | 0.23 | 0.32 | 0.32 | 0.53 | 0.57 | 0.53 | 0.47 | 0.49 | 0.52 |
| Compare8 all pixels | 0.93 | 0.11 | 0.01 | 0.01 | 0.00 | 0.00 | 0.00 | 0.00 | 0.00 | 0.00 | 0.00 | 0.00 |
| Multiply alpha | 1.66 | 0.61 | 0.59 | 0.64 | 0.61 | 0.62 | 0.61 | 0.62 | 0.61 | 0.62 | 0.62 | 0.64 |
| Unmultiply alpha | 0.97 | 0.25 | 0.24 | 0.26 | 0.21 | 0.21 | 0.21 | 0.22 | 0.23 | 0.23 | 0.28 | 0.27 |
| BGRA to YCoCg | 0.22 | 0.05 | 0.01 | 0.01 | 0.04 | 0.04 | 0.05 | 0.09 | 0.07 | 0.12 | 0.36 | 0.50 |
| YCoCg to BGRA | 0.21 | 0.01 | 0.02 | 0.02 | 0.14 | 0.16 | 0.18 | 0.23 | 0.25 | 0.32 | 0.98 | 0.72 |
| BGRA to YCoCg 4:2:0 | 0.29 | 0.00 | 0.01 | 0.01 | 0.09 | 0.10 | 0.08 | 0.13 | 0.15 | 0.17 | 0.35 | 0.54 |
| YCoCg 4:2:0 to BGRA |  | 0.01 | 0.03 | 0.04 | 0.16 | 0.15 | 0.18 | 0.19 | 0.23 | 0.24 | 0.73 | 0.67 |
| BGRA to A710 | 3.34 | 0.56 | 0.25 | 0.25 | 0.25 | 0.22 | 0.28 | 0.29 | 0.33 | 0.39 | 0.49 | 0.48 |
| A710 to BGRA | 4.49 | 0.43 | 0.29 | 0.34 | 0.13 | 0.12 | 0.12 | 0.13 | 0.13 | 0.15 | 0.16 | 0.15 |
| BGRA to YCbCr 4:2:0 | 1.59 | 0.46 | 0.32 | 0.38 | 0.32 | 0.32 | 0.33 | 0.33 | 0.33 | 0.37 | 0.43 | 0.50 |
| YCbCr 4:2:0 to BGRA | 1.16 | 0.66 | 0.39 | 0.35 | 0.34 | 0.31 | 0.30 | 0.30 | 0.29 | 0.31 | 0.28 | 0.27 |
| Multiply by 3 | 1.12 | 0.10 | 0.06 | 0.06 | 0.08 | 0.10 | 0.10 | 0.14 | 0.16 | 0.17 | 0.18 | 0.27 |
| Divide by 3 | 1.18 | 0.24 | 0.23 | 0.24 | 0.24 | 0.23 | 0.23 | 0.23 | 0.23 | 0.25 | 0.25 | 0.25 |
| Divide by 7 | 1.11 | 0.24 | 0.23 | 0.23 | 0.23 | 0.23 | 0.24 | 0.23 | 0.23 | 0.24 | 0.26 | 0.26 |
| Divide by 64 | 0.96 | 0.04 | 0.04 | 0.04 | 0.04 | 0.04 | 0.04 | 0.04 | 0.04 | 0.05 | 0.05 | 0.08 |

Median times:

| Function | 1x1 | 16x16 | 64x64 | 100x37 | 320x200 | 640x480 | 1280x720 | 1920x1080 | 1920x1200 | 2560x1440 | 3840x2160 | 7680x4320 |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| Copy | 0.07 | 0.00 | 0.00 | 0.00 | 0.02 | 0.06 | 0.08 | 0.11 | 0.12 | 0.15 | 0.40 | 0.68 |
| Move up | 1.13 | 1.14 | 1.21 | 1.00 | 0.98 | 0.91 | 0.78 | 0.76 | 0.76 | 0.86 | 0.98 | 1.01 |
| Move down | 1.14 | 1.27 | 1.23 | 1.01 | 0.98 | 0.84 | 0.77 | 0.79 | 0.79 | 0.85 | 1.04 | 1.13 |
| Move right |  | 0.51 | 1.06 | 0.86 | 0.92 | 0.99 | 1.00 | 1.00 | 1.00 | 1.00 | 1.03 | 0.99 |
| Compare32 equal | 1.31 | 0.88 | 0.76 | 0.83 | 0.68 | 0.57 | 0.29 | 0.29 | 0.28 | 0.29 | 0.30 | 0.41 |
| Compare32 first pixel | 0.82 | 0.92 | 0.93 | 0.97 | 0.85 | 0.70 | 0.29 | 0.29 | 0.28 | 0.29 | 0.28 | 0.42 |
| Compare32 middle pixel | 0.83 | 1.02 | 1.00 | 1.09 | 0.77 | 0.63 | 0.29 | 0.29 | 0.27 | 0.28 | 0.29 | 0.40 |
| Compare32 last pixel | 0.83 | 0.88 | 0.79 | 0.93 | 0.69 | 0.57 | 0.29 | 0.29 | 0.28 | 0.26 | 0.29 | 0.41 |
| Compare32 all pixels | 0.83 | 0.92 | 0.90 | 0.77 | 0.07 | 0.04 | 0.01 | 0.01 | 0.01 | 0.00 | 0.00 | 0.00 |
| Compare8 equal | 1.56 | 0.28 | 0.14 | 0.20 | 0.32 | 0.35 | 0.62 | 0.57 | 0.51 | 0.42 | 0.53 | 0.52 |
| Compare8 first pixel | 1.02 | 0.49 | 0.15 | 0.21 | 0.40 | 0.42 | 0.67 | 0.57 | 0.60 | 0.57 | 0.64 | 0.59 |
| Compare8 middle pixel | 1.03 | 0.44 | 0.17 | 0.20 | 0.37 | 0.39 | 0.55 | 0.58 | 0.52 | 0.47 | 0.60 | 0.56 |
| Compare8 last pixel | 1.02 | 0.38 | 0.16 | 0.22 | 0.33 | 0.35 | 0.56 | 0.50 | 0.35 | 0.53 | 0.53 | 0.54 |
| Compare8 all pixels | 1.02 | 0.12 | 0.01 | 0.01 | 0.00 | 0.00 | 0.00 | 0.00 | 0.00 | 0.00 | 0.00 | 0.00 |
| Multiply alpha | 1.67 | 0.59 | 0.58 | 0.58 | 0.60 | 0.61 | 0.61 | 0.58 | 0.61 | 0.62 | 0.59 | 0.78 |
| Unmultiply alpha | 0.98 | 0.23 | 0.23 | 0.23 | 0.21 | 0.22 | 0.21 | 0.22 | 0.23 | 0.24 | 0.29 | 0.29 |
| BGRA to YCoCg | 0.12 | 0.00 | 0.00 | 0.00 | 0.02 | 0.03 | 0.04 | 0.06 | 0.05 | 0.09 | 0.33 | 0.51 |
| YCoCg to BGRA | 0.21 | 0.00 | 0.01 | 0.01 | 0.05 | 0.12 | 0.11 | 0.17 | 0.18 | 0.16 | 0.88 | 0.73 |
| BGRA to YCoCg 4:2:0 | 0.29 | 0.00 | 0.00 | 0.01 | 0.03 | 0.05 | 0.04 | 0.08 | 0.07 | 0.09 | 0.39 | 0.55 |
| YCoCg 4:2:0 to BGRA |  | 0.00 | 0.01 | 0.01 | 0.07 | 0.08 | 0.10 | 0.12 | 0.14 | 0.15 | 0.69 | 0.71 |
| BGRA to A710 | 3.37 | 0.56 | 0.25 | 0.25 | 0.25 | 0.27 | 0.28 | 0.30 | 0.37 | 0.47 | 0.51 | 0.48 |
| A710 to BGRA | 4.44 | 0.44 | 0.27 | 0.31 | 0.13 | 0.12 | 0.12 | 0.12 | 0.12 | 0.15 | 0.16 | 0.15 |
| BGRA to YCbCr 4:2:0 | 1.63 | 0.46 | 0.32 | 0.38 | 0.33 | 0.32 | 0.34 | 0.35 | 0.34 | 0.40 | 0.45 | 0.45 |
| YCbCr 4:2:0 to BGRA | 1.10 | 0.67 | 0.39 | 0.35 | 0.35 | 0.31 | 0.31 | 0.30 | 0.30 | 0.31 | 0.29 | 0.28 |
| Multiply by 3 | 1.13 | 0.10 | 0.06 | 0.06 | 0.08 | 0.08 | 0.11 | 0.15 | 0.17 | 0.13 | 0.17 | 0.25 |
| Divide by 3 | 0.89 | 0.24 | 0.24 | 0.25 | 0.25 | 0.25 | 0.24 | 0.24 | 0.25 | 0.26 | 0.26 | 0.27 |
| Divide by 7 | 0.90 | 0.25 | 0.24 | 0.24 | 0.25 | 0.25 | 0.24 | 0.24 | 0.23 | 0.27 | 0.27 | 0.26 |
| Divide by 64 | 1.11 | 0.05 | 0.04 | 0.04 | 0.04 | 0.04 | 0.04 | 0.04 | 0.05 | 0.05 | 0.07 | 0.09 |

To know the noise, the program also timed C against itself. In half of the cases, the ratio was at most 0.02 away from 1. In 90% of them, it was at
most 0.11 away from 1 for the images from 100x37. For the best times, it was 0.40 at 16x16 and 0.16 at 64x64.

`c_interface_speed` also measures rows with padding, images that are not aligned to 16 bytes, and regions of a larger image. From 16x16, the cases
where a ratio is above 1.05 are:

- **Move, for small images**: up to 1.27 at 16x16, which is 2 ns, and 1.23 at 64x64, which is 21 ns. The latter was between 1.02 and 1.06
  in other builds of the same code. With padding, the median was up to 1.31 at 100x37. Moving down at 7680x4320 was at 1.05 to 1.19 in some runs, and 0.91 to 1.03 in others.
- **Compare32 with one change, for small images that are unaligned or part of a larger one**: up to 1.25 at 64x64, 1.17 at 100x37 and 1.15 at 320x200.
  For aligned images, only 1.09 at 100x37.
- **A few cases where only the median or the best time is above**, and which change between runs.

For one pixel, the functions check their arguments, and C does not. In the medians, this takes up to 24 ns more for the A710 functions,
11 ns for BGRA to YCbCr 4:2:0, and 5 ns for the others.

### With a single thread

The same functions, with `threads=1` for both libraries. This compares the code itself, without the pools. The other functions use no
thread in both libraries.

Best times:

| Function | 1x1 | 16x16 | 64x64 | 100x37 | 320x200 | 640x480 | 1280x720 | 1920x1080 | 1920x1200 | 2560x1440 | 3840x2160 | 7680x4320 |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| Copy | 0.15 | 0.16 | 0.22 | 0.15 | 0.65 | 0.77 | 1.02 | 0.99 | 0.99 | 0.99 | 0.56 | 0.61 |
| Compare32 equal | 1.33 | 0.85 | 0.76 | 0.86 | 0.68 | 0.82 | 1.03 | 1.01 | 1.00 | 1.01 | 0.98 | 1.16 |
| Compare32 first pixel | 0.79 | 0.92 | 0.93 | 0.98 | 0.85 | 0.82 | 1.04 | 1.01 | 0.92 | 1.01 | 0.98 | 1.19 |
| Compare32 middle pixel | 0.79 | 0.97 | 1.02 | 1.11 | 0.78 | 0.85 | 1.07 | 1.07 | 1.03 | 1.12 | 1.08 | 1.14 |
| Compare32 last pixel | 0.79 | 0.86 | 0.80 | 0.94 | 0.69 | 0.82 | 0.96 | 1.00 | 0.96 | 0.99 | 0.98 | 1.15 |
| BGRA to YCoCg | 0.14 | 0.10 | 0.08 | 0.06 | 0.13 | 0.14 | 0.16 | 0.16 | 0.17 | 0.21 | 0.19 | 0.20 |
| YCoCg to BGRA | 0.21 | 0.22 | 0.20 | 0.14 | 0.17 | 0.20 | 0.24 | 0.26 | 0.25 | 0.27 | 0.29 | 0.30 |
| BGRA to YCoCg 4:2:0 | 0.29 | 0.05 | 0.15 | 0.10 | 0.17 | 0.17 | 0.19 | 0.18 | 0.18 | 0.20 | 0.25 | 0.27 |
| YCoCg 4:2:0 to BGRA |  | 0.18 | 0.18 | 0.11 | 0.18 | 0.19 | 0.19 | 0.19 | 0.18 | 0.19 | 0.23 | 0.26 |

Median times:

| Function | 1x1 | 16x16 | 64x64 | 100x37 | 320x200 | 640x480 | 1280x720 | 1920x1080 | 1920x1200 | 2560x1440 | 3840x2160 | 7680x4320 |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| Copy | 0.15 | 0.16 | 0.22 | 0.15 | 0.65 | 0.76 | 0.95 | 0.99 | 0.99 | 0.97 | 0.56 | 0.62 |
| Compare32 equal | 1.30 | 0.89 | 0.75 | 0.85 | 0.68 | 0.81 | 1.04 | 1.02 | 1.01 | 0.99 | 1.13 | 1.16 |
| Compare32 first pixel | 0.80 | 0.92 | 0.92 | 0.98 | 0.85 | 0.81 | 1.04 | 1.02 | 0.98 | 1.00 | 1.11 | 1.16 |
| Compare32 middle pixel | 0.80 | 1.01 | 1.00 | 1.08 | 0.77 | 0.84 | 1.08 | 1.07 | 1.09 | 1.20 | 1.14 | 1.18 |
| Compare32 last pixel | 0.80 | 0.89 | 0.79 | 0.93 | 0.69 | 0.81 | 1.02 | 1.00 | 0.97 | 0.97 | 1.10 | 1.16 |
| BGRA to YCoCg | 0.14 | 0.10 | 0.08 | 0.06 | 0.13 | 0.14 | 0.16 | 0.17 | 0.18 | 0.24 | 0.22 | 0.23 |
| YCoCg to BGRA | 0.21 | 0.22 | 0.20 | 0.14 | 0.17 | 0.20 | 0.24 | 0.25 | 0.26 | 0.29 | 0.32 | 0.36 |
| BGRA to YCoCg 4:2:0 | 0.29 | 0.05 | 0.15 | 0.10 | 0.17 | 0.18 | 0.19 | 0.18 | 0.19 | 0.21 | 0.28 | 0.29 |
| YCoCg 4:2:0 to BGRA |  | 0.18 | 0.18 | 0.11 | 0.18 | 0.19 | 0.19 | 0.18 | 0.18 | 0.19 | 0.22 | 0.27 |

`Xpp_Compare32` loads its input in advance from 250,000 pixels, which took it from 1.14 to 0.98 for the best time at 3840x2160. At 7680x4320 it
still takes 1.14 to 1.19 times as long as C, and at 3840x2160 the median is 1.10 to 1.14. A change in the middle of the image gives up to 1.20 from 1280x720.
With the pool, it takes less than half of the time of C for these sizes.

### Choices

- With the pool, 8 threads were the best or nearly for all sizes from 640x480 to 3840x2160, also when the calls are 8 ms apart
  (`mode=paced`) and the threads sleep in between. 12 threads gained little more.
- Without the pool, starting threads gains nothing at 1280x720.
- Writes that do not use the caches make the call faster from 2560x1440, but at this size the median of the call and one read of the result took
  1.2 to 1.4 times as long, because the result must come back from the memory. So they start at a higher limit.
- They go through a buffer with the length of a row, or less, at the same place in a page as the destination. Copying straight from the source was
  not faster, and took longer when the source was a little before the destination in a page.
- Loading the input in advance took 13 to 18% off the best time of YCoCg to BGRA from 2560x1440 to 3840x2160.

## Tests

- `tests/c_interface.rs`: invalid arguments, places and layouts of images, tables, and moves of all short widths with all kinds of
  overlap.
- `tests/large_images.rs`: the functions that use threads, above the limits and with several layouts, against the same functions
  called for two rows at a time. The rectangles of the comparison are checked against the tiles of the changes.
- `src/large.rs`: whether rows overlap, for random layouts, against a comparison of all their bytes. The steps are positive,
  negative, null, or shorter than a row, and the planes alternate.
- `src/uncached.rs`: writes at all alignments, of whole rows and in parts.
- `src/pool.rs`: several callers at the same time, while the threads end and start again, and panics.
- `tests/threads.rs`: the settings, and the same results with all of them.
- `tests/simd.rs`: the value of the `Xpp_Simd` functions.
- `tests/reference.rs`: all functions against the C library, called with the same addresses on copies of the same memory. All
  of the memory is compared, so writes outside of the images are found too. Ignored by default. Run them with
  `cargo test --release -p xpp-ffi -- --include-ignored`, and `XPP_REFERENCE_LIBRARY` set to a DLL made from the C library.
  The notes of `xmf-xpp` tell how to make it.
- `tests/installed`: a C program that links the installed library, and one that unloads a DLL while it has threads. See its
  `CMakeLists.txt`.
- `cargo run --release -p xpp-ffi --example c_interface_speed`: the measurements above.
