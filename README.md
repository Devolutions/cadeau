# Cadeau: performance primitives and media foundation

Cadeau 🎁 (pronounced /kado/, the French word for "gift") is a project providing reusable performance primitives and media foundation functions. Dealing with pixel buffers is tricky (color conversion, copying/moving regions, comparing framebuffers, etc), but it also tends to complexify the build system with special tooling. Loading and saving common image file formats, or compressing framebuffers into a playable video file format, requires third-party libraries that make dependency management harder. What if you could solve those issues *once* and remove the burden from consumer projects? That's what Cadeau is - a true gift!

## XPP: eXtreme Performance Primitives

Core performance primitives inspired by the [Intel Integrated Performance Primitives](https://www.intel.com/content/www/us/en/developer/tools/oneapi/ipp.html): color conversion, copy, move, comparison and alpha.

libxpp is a static library with a C interface, whose headers are in `include/xpp`. It is written in Rust, with SIMD code for all processors that have SSE2 or NEON. Comparing and moving pixels also use AVX2 if the processor has it. For images from about 640x480 pixels, copy, the comparison of pixels and the YCoCg conversions use a pool of up to 8 threads. `xpp/threads.h` and the variables `XPP_THREADS` and `XPP_THREAD_POOL` change or disable this, see [the notes](rust/xpp-ffi/PORTING.md#threads). With CMake:

```cmake
find_package(cadeau REQUIRED CONFIG) # Set cadeau_DIR to lib/cmake/xpp in the folder of `cmake --install`.
target_link_libraries(program PRIVATE xpp) # And xmf for libxmf.
```

Without CMake, define `XPP_STATIC` on Windows, and link the system libraries that Rust needs: `kernel32 ntdll userenv ws2_32 dbghelp advapi32` on Windows, `pthread dl m` on Linux. [Its notes](rust/xpp-ffi/PORTING.md) tell what to do when a program contains other Rust static libraries.

## XMF: eXtreme Media Foundation

libxmf reads and writes images, and records, plays and edits videos. It is a shared library with a C interface, whose headers are in `libxmf`, and in `include/xmf` once installed, so that an application can also load it while it runs, only when it needs it. It is written in Rust, with its own codecs. The functions are also in the crate [cadeau](rust/cadeau/README.md) for Rust, and in the package `Devolutions.Cadeau` for .NET.

[The guide](docs/guide.md) has examples in C, Rust and C#: record, record live, decode, make a thumbnail, cut, repair, and show a screen on another computer.

| | Formats |
| --- | --- |
| Images | BMP, PNG, JPEG, WebP, AVIF |
| Video, to record and to play | VP8, VP9, AV1, H.264 |
| Sound | Opus, and Vorbis to play |
| Files | WebM (VP8, VP9, AV1, Opus and Vorbis), MP4 (H.264 and Opus) |

 * **Record** a screen, with sound, events and tags. The size of the screen can change, a screen that does not change takes no space, and a recording can last for weeks.
 * **Record live**: the same stream goes to viewers while it is recorded. Those who come late start at the last key frame.
 * **Read** the packets of a file from any time, decode them to pictures, and make thumbnails and short clips.
 * **Edit** WebM files without encoding them again: cut, join, split, and remove the parts where nothing happens.
 * **Check and repair** files that were interrupted or damaged.
 * **Encrypt** WebM files, while they are recorded or later, and the MP4 files of any program. Browsers made from Chromium play them with the key: for MP4 files, this needs Media Source and a copy in fragments.

[cadeau-wasm](rust/cadeau-wasm/README.md) records and plays WebM with VP8 and VP9 in a browser, as WebAssembly.

[cadeau-player](rust/cadeau-player/README.md) plays a recording in a web page, with a timeline and a list of its events.

### Which codec?

| Codec | When |
| --- | --- |
| VP8 | The default. It takes little processor time, and browsers play it. |
| VP9 | A better picture, mostly after a change of the whole screen, for more processor time and memory. |
| AV1 | Sharp text in small files, for more processor time. Old devices cannot play it. |
| H.264 | MP4 files, which nearly all programs and devices play. Old Apple devices do not play their sound. |

## Command-line tool

`cadeau` works with recordings without writing a program. It only needs its own file, not libxmf. It is not released yet: `cargo build --release -p cadeau-cli` in the `rust` directory makes `rust/target/release/cadeau`.

| Command | What it does |
| --- | --- |
| `info` | Tells what a recording has, and what is wrong in it |
| `events` | Gives the events and other texts, as text, JSON or CSV |
| `picture`, `thumbnails` | Save what a recording shows at a time, or small pictures of all of it, as PNG, JPEG, WebP, AVIF or BMP |
| `still` | Tells when nothing happens, for instance so that the web player can skip it |
| `cut`, `join`, `split`, `shorten` | Edit files without encoding them again: WebM, and for all but `shorten` also the MP4 and MOV files of any program |
| `tag` | Copies an MP4 file with other tags, chapters or covers |
| `segment` | Writes an MP4, Matroska or WebM file as many small ones, for HLS and DASH players |
| `remux` | Makes a copy where players can seek, from a recording that was interrupted or that a browser made. Also copies Matroska files to WebM, and between these two and MP4 |
| `edit` | Changes the title, tags, chapters and attached files of a WebM or Matroska file, without a copy |
| `extract` | Saves one track of a WebM or Matroska file in the usual format of its codec, or an attached file |
| `convert` | Makes a copy with another video codec: VP8, VP9 or AV1 in WebM or MP4, or H.264 in MP4 |
| `hide` | Makes a copy where areas of the pictures are black, a time is silent, or some texts are removed, for instance when a password was recorded. It tells what the copy still has |
| `check`, `repair` | Tell what is damaged, and copy the rest |
| `verify` | Tells whether a signed recording is complete and unchanged. Only the recording itself proves it: copies have no signatures |
| `encrypt`, `decrypt` | Make a copy that needs a key, or that no longer needs it: WebM, and the MP4 and MOV files of any program |

```powershell
cadeau info recording.webm
cadeau cut recording.webm --start 1:30 --end 2:00 -o part.webm
cadeau thumbnails recording.webm --count 10 -o small.jpg
cadeau hide recording.webm --area 300x40+100+200@1:30-2:00 --texts 1:30-2:00 -o hidden.webm
cadeau encrypt recording.webm --key key.txt -o encrypted.webm
cadeau verify recording.webm --public-key public.txt
```

Only `edit` changes the recording itself, and a file is only replaced with `--force`. A key comes from a file or from the standard input, never from the command line, where others could see it. Many commands have `--json` for programs. `cadeau COMMAND --help` tells the rest, and `cadeau --help` tells the exit codes.

## Building

With CMake 3.15 or later, Ninja and [Rust](https://rustup.rs). `rustup` installs the right version of Rust by itself. On Windows, use a developer prompt of Visual Studio.

```powershell
cmake -S . -B build -G Ninja -DCMAKE_BUILD_TYPE=Release
cmake --build build
cmake --install build --prefix install
```

`-DWITH_XMF=OFF` only builds libxpp. When building for another platform, add its Rust target first, for instance with `rustup target add aarch64-pc-windows-msvc` in the `rust` directory.

`-DXMF_FEATURES` makes a smaller libxmf, with only some codecs. It is `all`, `none`, or a list such as `-DXMF_FEATURES="opus;webp"`:

| Feature | What needs it | Size |
| --- | --- | ---: |
| `av1` | AV1, and AVIF images | 1,690 KB |
| `signatures` | Signed recordings | 1,010 KB |
| `h264` | H.264, also for remote desktops. MP4 files can be read, checked and repaired without it. | 1,000 KB |
| `opus` | Opus, and the sound of recordings | 600 KB |
| `webp` | WebP images | 280 KB |
| `vorbis` | Vorbis | 170 KB |
| `jpeg` | JPEG images | 110 KB |
| `encryption` | Recordings with a key | 50 KB |

The sizes are about those in `xmf.dll` for Windows x64, which has 4,610 KB without any feature, and 9,570 KB with all.

VP8, VP9, PNG, BMP and the WebM and MP4 files are always there. So are all the functions: those that need a missing feature return an error, as their headers tell.

The code is in the `rust` directory, one crate for each codec and container. To work on it, Cargo is enough:

```powershell
cd rust
cargo test --release --workspace --exclude cadeau --exclude xmf-sys
cargo test -p cadeau -p xmf-sys --no-default-features --features xmf,dlopen
```

Most crates have a `PORTING.md` with their design, their limits and their measurements.

## Differences from the C and C++ version

The functions that existed have the same names and parameters, and a recording is still VP8 in WebM unless the application asks for something else. What changes:

 * CMake and Rust are all it takes to build. Conan, Halide, libvpx, libwebm, libpng and zlib are gone.
 * AV1, H.264, Opus, Vorbis, JPEG, WebP, AVIF, MP4, live streams, thumbnails, editing and repairing are new.
 * On Linux and macOS, libxmf only exports the functions of its headers, as on Windows.
 * A few details at the limits, such as sizes that are not supported, are in the notes of [libxmf](rust/xmf-ffi/PORTING.md) and [libxpp](rust/xpp-ffi/PORTING.md).

## Third-party software

[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md) has the licenses of the third-party software in the XPP and XMF libraries. It must be distributed along with them.
