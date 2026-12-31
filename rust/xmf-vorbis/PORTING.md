# Porting notes

This crate decodes Vorbis I sound. It follows the [specification](https://xiph.org/vorbis/doc/Vorbis_I_spec.html) and is derived from libvorbis 1.3.7 (commit `0657aee69dec8508a0011f47f3b69d7538e9d262`). There is no encoder.

## Same results as libvorbis

The specification does not say how to round, so that decoders can give samples that are a little different. This crate does the same operations on 32-bit floating-point numbers as libvorbis, in the same order, only on several numbers at once. All the samples have the same bits as those of libvorbis: the largest difference is 0. The only exceptions are the sign of zero, and which "not a number" a damaged stream gives.

This is for a libvorbis whose compiler keeps the order of the operations. Many builds do not: with `-ffast-math`, the last bits change.

The tables of sines come from the `sin` and `cos` of the system, with 64 bits, as in libvorbis. A system with another last bit could round one of them to another 32-bit number.

| C | Rust |
| --- | --- |
| `vorbis_synthesis_headerin`, `vorbis_synthesis_init`, `vorbis_block_init` | `Decoder::new`, with the private data of a WebM track |
| `vorbis_synthesis`, `vorbis_synthesis_blockin`, `vorbis_synthesis_pcmout`, `vorbis_synthesis_read` | `Decoder::decode`, with `f32` or `i16` |
| `vorbis_synthesis_restart` | `Decoder::reset` |
| `vorbis_packet_blocksize` | `Decoder::block_len` |
| None | `Decoder::packet_len`, `Decoder::nominal_len`: the number of samples of a packet without decoding it |

The 16-bit samples are those of `ov_read` of libvorbisfile: multiplied by 32768, rounded to the nearest number, or the even one of two, and limited.

| File of libvorbis | Module |
| --- | --- |
| `info.c`, `mapping0.c` (headers) | `header` |
| `synthesis.c`, `block.c`, `mapping0.c` | `decoder` |
| `sharedbook.c`, `codebook.c` | `codebook` |
| `floor0.c`, `lsp.c` | `floor0` |
| `floor1.c` | `floor1`, `decibels` |
| `res0.c` | `residue` |
| `mdct.c` | `mdct` |
| `window.c` | `window` |
| `bitwise.c` of libogg | `bits` |

### Differences

- More than 8 channels are an error, because the specification does not tell what they are.
- All the codebooks of a stream can have 2^20 codes and 2^22 numbers, so that a small header cannot ask for a lot of memory. The largest of the files below have 19413 codes and 85928 numbers.
- The decoder does not know the positions of an Ogg file, nor the times of a WebM file, so that it does not cut the end of the sound. The caller does it.
- The header with the comments is not read.

As in libvorbis, a packet that ends too early is not an error: the rest of the spectrum is missing. An error leaves the decoder as it was.

## Speed

Time of `Decoder::decode`, with 1.00 for libvorbis, on one thread. libvorbis is the faster of two builds of Clang 23, with `-O3` and with `-O3 -ffast-math`. It gives the channels apart, and this crate also puts the samples in turn. For the 16-bit samples, the program that calls libvorbis converts them.

| File | `f32` | `i16` |
| --- | --- | --- |
| Mono, quality 4 | 0.46 | 0.47 |
| Mono at 16 kHz | 0.48 | 0.44 |
| Stereo, quality 0 | 0.52 | 0.52 |
| Stereo, quality 3 | 0.45 | 0.47 |
| Stereo, quality 6 | 0.49 | 0.44 |
| Stereo, quality 10 | 0.34 | 0.31 |
| Stereo at 48 kHz, quality 5 | 0.45 | 0.44 |
| 6 channels, quality 4 | 0.58 | 0.48 |
| Encoder of FFmpeg, stereo | 0.38 | 0.38 |
| Old encoder (beta 4), stereo | 0.59 | 0.58 |
| Floor 0, stereo | 0.56 | 0.53 |

The gain comes from:

- `mdct`: libvorbis keeps complex numbers together, and sorts them at the end. Here, the real and imaginary parts are apart, and each step puts its results where the next one needs them, so that all the steps use vectors.
- `codebook`: a table gives the code of the next 10 bits at once, and the vectors are in the order of the codes.
- The other loops use vectors of four numbers, with the instructions that all x86-64 processors have.

## Tests

`cargo test` uses the streams of `tests/data`, damaged ones and random ones.

The tests that need libvorbis are ignored by default. The library must have the functions of `win32/vorbis.def` for the decoder, and a compiler that keeps the order of the operations, such as Clang with `-O3 -ffp-contract=off` and without `-ffast-math`.

```powershell
$env:XMF_VORBIS_REFERENCE = "path of vorbis.dll"; $env:XMF_VORBIS_FILES = "folder of Ogg files"; cargo test --release -p xmf-vorbis -- --include-ignored
```

They compare each sample:

- of the 21 files of <https://fate-suite.ffmpeg.org/vorbis/>, some of them from the encoders before version 1.0, with the first type of floor;
- of files from the encoders of libvorbis and FFmpeg, with 1 to 8 channels, from 8 to 192 kHz, at all qualities;
- of the same files with damaged packets and headers, which must also give the same errors;
- of 3000 streams whose settings are random (codebooks, both types of floors, the three types of residues, sizes of blocks, coupled channels), with 36000 random packets.
