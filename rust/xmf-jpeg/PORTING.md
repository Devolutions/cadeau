# Porting notes

How this crate reads JPEG files with the same pixels as libjpeg-turbo 3.2.2, and writes the same files.

The C library `xmf.dll` never had JPEG pictures, so there is no original function to replace. The code is derived from libjpeg-turbo, and from the specification of the format ([ITU-T T.81](https://www.w3.org/Graphics/JPEG/itu-t81.pdf)). No other JPEG implementation was used. `README.ijg` is the original file, as its license asks.

## Decoder

`Decoder` gives the pixels that libjpeg-turbo gives with its default settings: the accurate transform (`JDCT_ISLOW`), and the interpolated colors (`do_fancy_upsampling`).

| Part of libjpeg-turbo | Module of `decoder` |
| --- | --- |
| `jdmarker.c`, `jdapimin.c`, `jdinput.c` | `markers` |
| `jdhuff.c`, `jdphuff.c` | `bit_reader`, `huffman`, `entropy` |
| `jstdhuff.c` | `huffman` |
| `jdcoefct.c` | `coefficients` |
| `jidctint.c`, `jidctint-sse2.asm` | `transform` |
| `jdsample.c` | `upsample` |
| `jdmainct.c` | `planes` |
| `jdcolor.c`, `jdcolext-sse2.asm`, `cmyk.h` | `color` |

It reads baseline, extended and progressive files with 8 bits per sample, which are gray, YCbCr, RGB, CMYK or YCCK. As in the programs of libjpeg-turbo, CMYK pictures are converted without a color profile, so their colors are approximate.

What makes it faster than the SSE2 code, without changing the pixels:

- The table of the codes also gives the value of the coefficients that have few bits.
- The transform has a shorter version for the blocks that only have some of the first ten coefficients.
- A map of the coefficients that are not zero tells the scans that refine a progressive picture where they are.

### Differences

- What is certainly wrong is an error: missing data, unknown codes, coefficients after the last one of a block, restart markers in the wrong order, progressive scans in an impossible order, and missing scans. libjpeg-turbo gives a warning or nothing, and goes on with other colors.
- What does not change the pixels is accepted: useless bytes before a marker, wrong scan parameters in a file that is not progressive, unknown versions of JFIF, and a missing end marker when all the components are complete. libjpeg-turbo gives a warning, and the pixels.
- The other tables and segments after the only scan of a picture are not read.
- Coefficients that do not fit in 16 bits, which only damaged files have, can give other pixels. So do the C code and the SIMD code of libjpeg-turbo between them.
- A file can have 500 scans.

### Left out

Arithmetic coding, 12 bits per sample, files without loss, hierarchical files, a number of rows that is only known after the picture, sampling factors that are not multiples of each other, decoding to other formats than BGRA, cropping, scaling, incremental decoding, color profiles, and the orientation that some cameras add.

## Encoder

`Encoder` gives the files of `cjpeg -quality`, byte for byte, with the accurate transform (`JDCT_ISLOW`): baseline, YCbCr, in one scan.

| Part of libjpeg-turbo | Module of `encoder` |
| --- | --- |
| `jcparam.c`, `jcmarker.c`, `jccoefct.c`, `jcprepct.c` | `mod` |
| `jccolor.c`, `jcsample.c` | `color` |
| `jfdctint.c`, `jfdctint-sse2.asm`, `jcdctmgr.c`, `jquanti-sse2.asm` | `transform` |
| `jchuff.c` | `entropy`, `huffman` |

The tables of the codes are made for the picture unless the caller asks for the usual ones, as with `cjpeg -optimize`. From the quality 90, each pixel keeps its colors, as with `cjpeg -sample 1x1`: small colored text is blurred otherwise. `cjpeg` always uses `2x2` by default.

What makes it faster than the SSE2 code, without changing the files:

- The symbols of the blocks and the numbers after them are kept instead of the coefficients, so that the coefficients are only read once. The table of the codes has a place for these numbers, so that both are written at once.
- The factors of the colors have a known sum, so that the colors need two products less for each value.
- Blocks of one color, which screens have a lot of, have no transform.

### Differences

- The tables of the coefficients always have 8 bits, as with `cjpeg -baseline`. `cjpeg` alone gives larger numbers below the quality 25, that some programs do not read.
- The numbers of symbols have 64 bits, so that the tables of very large pictures are right too.

### Left out

Progressive files, gray and CMYK files, restart markers, arithmetic coding, 12 bits per sample, smoothing, other tables of coefficients, color profiles and other segments.

## Tests

The tests `reference` compare the crate with libjpeg-turbo. [`tests/decoding/main.rs`](tests/decoding/main.rs) and [`tests/encoding/main.rs`](tests/encoding/main.rs) tell how to run them. `examples/compare_speed.rs` compares the speeds.
