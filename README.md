# Cadeau: performance primitives and media foundation

Cadeau 🎁 (pronounced /kado/, the French word for "gift") is a project providing reusable performance primitives and media foundation functions. Dealing with pixel buffers is tricky (color conversion, copying/moving regions, comparing framebuffers, etc), but it also tends to complexify the build system with special tooling. Loading and saving common image file formats, or compressing framebuffers into a playable video file format, requires third-party libraries that make dependency management harder. What if you could solve those issues *once* and remove the burden from consumer projects? That's what Cadeau is - a true gift!

## XPP: eXtreme Performance Primitives

Core performance primitivates inspired by the [Intel Integrated Performance Primitives](https://www.intel.com/content/www/us/en/developer/tools/oneapi/ipp.html). This library is designed to provide optimized image processing functions with minimal dependencies (libc only), using three approaches:

 * generic: naive, unoptimized implementation in pure C
 * SIMD: optimized implementation using SIMD intrinsics in C
 * Halide: optimized implementation using SIMD and Halide AOT

[Halide](https://halide-lang.org/) is a fairly complex *build-time* dependency, but we use it to generate functions ahead-of-time (AOT) rather than just-in-time (JIT). The resulting code is linked within the library with a minimal Halide runtime. The CMake build system streamlines Halide usage so you don't have to deal with it directly, and benefit from optimized functions that frequently *beat* their handcrafted SIMD equivalents. Yes, Halide is THAT good!

## XMF: eXtreme Media Foundation

Media foundation library built on top of the core performance primitives that supports image and video formats, using third-party dependencies:

 * JPEG: libjpeg-turbo
 * PNG: the [png](https://crates.io/crates/png) crate, with a zlib implementation in Rust
 * WebM: Rust code derived from libwebm for the files, and from libvpx for the VP8 and VP9 video

libxmf is written in Rust. Its code is in the `rust` directory, and CMake builds it with `cargo`, so [Rust](https://rustup.rs) is needed to build the library. When building for another platform, add its target first, for instance with `rustup target add aarch64-pc-windows-msvc` in the `rust` directory.

libxmf is built as a shared library to faciliate importing all dependencies at once, but also to make it possible to load it as an optional runtime component. Advanced users may prefer to link everything statically into their application and that's fine too, it's just a bit more work.

## Building

With CMake, Rust, and [Halide](https://github.com/halide/Halide/releases), whose directory is in `HALIDE_ROOT_DIR`:

```powershell
cmake -S . -B build -G Ninja -DCMAKE_BUILD_TYPE=Release
cmake --build build
```

`-DWITH_HALIDE=OFF` builds without Halide.

## Third-party software

[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md) has the licenses of the third-party software in the XMF library. It must be distributed along with the library.
