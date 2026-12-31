# Cadeau: performance primitives and media foundation

Cadeau 🎁 (pronounced /kado/, the French word for "gift") is a project providing reusable performance primitives and media foundation functions. Dealing with pixel buffers is tricky (color conversion, copying/moving regions, comparing framebuffers, etc), but it also tends to complexify the build system with special tooling. Loading and saving common image file formats, or compressing framebuffers into a playable video file format, requires third-party libraries that make dependency management harder. What if you could solve those issues *once* and remove the burden from consumer projects? That's what Cadeau is - a true gift!

## XPP: eXtreme Performance Primitives

Core performance primitives inspired by the [Intel Integrated Performance Primitives](https://www.intel.com/content/www/us/en/developer/tools/oneapi/ipp.html): color conversion, copy, move, comparison and alpha.

libxpp is a static library with a C interface, whose headers are in `include/xpp`. It is written in Rust, with SIMD code for all processors that have SSE2 or NEON. Comparing and moving pixels also use AVX2 if the processor has it. For images from about 640x480 pixels, copy, the comparison of pixels and the YCoCg conversions use a pool of up to 8 threads. `xpp/threads.h` and the variables `XPP_THREADS` and `XPP_THREAD_POOL` change or disable this, see [the notes](rust/xpp-ffi/PORTING.md#threads). With CMake:

```cmake
find_package(cadeau REQUIRED CONFIG) # Set cadeau_DIR to lib/cmake/xpp in the folder of `cmake --install`.
target_link_libraries(program PRIVATE xpp)
```

Without CMake, define `XPP_STATIC` on Windows, and link the system libraries that Rust needs: `kernel32 ntdll userenv ws2_32 dbghelp advapi32` on Windows, `pthread dl m` on Linux. [Its notes](rust/xpp-ffi/PORTING.md) tell what to do when a program contains other Rust static libraries.

## XMF: eXtreme Media Foundation

Media foundation library built on top of the core performance primitives that supports image and video formats, using third-party dependencies:

 * BMP: Rust code of this repository
 * PNG: the [png](https://crates.io/crates/png) crate, with a zlib implementation in Rust
 * WebP: Rust code of this repository, derived from libwebp, with the VP8 code of the video
 * WebM: Rust code derived from libwebm for the files, and from libvpx for the VP8 and VP9 video

libxmf is written in Rust too.

The same codecs also run in a browser, as WebAssembly: [cadeau-wasm](rust/cadeau-wasm/README.md) records and plays WebM there.

libxmf is built as a shared library to faciliate importing all dependencies at once, but also to make it possible to load it as an optional runtime component. Advanced users may prefer to link everything statically into their application and that's fine too, it's just a bit more work.

## Building

With CMake and [Rust](https://rustup.rs). The code is in the `rust` directory, and CMake builds it with `cargo`:

```powershell
cmake -S . -B build -G Ninja -DCMAKE_BUILD_TYPE=Release
cmake --build build
```

When building for another platform, add its Rust target first, for instance with `rustup target add aarch64-pc-windows-msvc` in the `rust` directory.

## Third-party software

[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md) has the licenses of the third-party software in the XPP and XMF libraries. It must be distributed along with them.
