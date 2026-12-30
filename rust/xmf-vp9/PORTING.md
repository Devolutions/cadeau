# Porting notes

How this crate replaces libvpx 1.10.0 behind `XmfVpxDecoder`, `XmfVpxImage` and `XmfVpxEncoder`, for VP9 only.

# Decoder

## API

| C | Rust |
| --- | --- |
| `XmfVpxDecoder_Create` | `Decoder::new`. It cannot fail. The `w` and `h` of the configuration are not needed: libvpx ignores them for VP9. |
| `XmfVpxDecoder_Decode` | `Decoder::decode` |
| `XmfVpxDecoder_GetNextFrame` | `Decoder::next_frame`. `None` is `NO_FRAME_AVAILABLE`. |
| `XmfVpxDecoder_Destroy` | `Drop` |
| `XmfVpxImage_GetWidth`, `GetHeight` | `Frame::width`, `Frame::height` |
| `XmfVpxImage_GetPlane`, `GetStride` | `Plane::data`, `Plane::stride`, in bytes. As with libvpx, there can be padding at the end of the rows. |
| `XmfVpxImage_GetColorSpace`, `GetColorRange` | `Frame::color_space() as i32`, `Frame::color_range() as i32` |

A `Frame` is valid until the next call to `decode`, as with libvpx. Clone it to keep it longer: this does not copy the samples, but keeps the memory of the decoder in use.

`XmfVpxImage_GetFormat` returns a `vpx_img_fmt_t`: `0x102` for `I420`, `0x105` for `I422`, `0x106` for `I444`, `0x107` for `I440`, plus `0x800` if the bit depth is not 8. Samples then take two bytes.

`XmfVpxEncoder` does not write the colors in the VP9 stream, only in the WebM track. So `color_space` and `color_range` are "unknown" and "studio" for recordings that are really full range BT.709. libvpx returns the same values.

## Errors

`decode` fails for the same packets as libvpx, with the exceptions listed in "Differences". These codes are the closest for `XmfVpxDecoderError`, but libvpx does not always choose the same one:

| `DecodeError` | C |
| --- | --- |
| `EmptyPacket` | Return -1 and keep the last error |
| `Unsupported` | `VPX_CODEC_UNSUP_BITSTREAM` (5) |
| `Corrupt` | `VPX_CODEC_CORRUPT_FRAME` (7) |
| `KeyFrameRequired` | `VPX_CODEC_ERROR` (1) before the first key frame, then `VPX_CODEC_CORRUPT_FRAME` (7) |
| `FrameTooLarge`, `OutOfMemory` | `VPX_CODEC_MEM_ERROR` (2) |

## Behavior kept from libvpx

- A packet gives at most one frame: the last one of a superframe, or nothing if that one is hidden.
- After an error in a frame, packets fail until a key frame or an intra-only frame. A packet that only shows an old frame gives nothing.
- A new motion vector with a component below -16383 or above 16382, in 1/8 samples, is an error. Predicted ones are not checked.
- A damaged superframe index is an error, but the next packet can be decoded.
- Data can follow a frame without a superframe index. It is decoded as another frame, after skipping zeros.
- The inverse transforms for 8-bit samples keep 16 bits between their steps, like the vector functions of libvpx: some sums saturate and the others wrap. This matters for correct streams too, because libvpx codes black and white patterns with coefficients that need more, when the quantizer is high. The C functions of libvpx, and sometimes the own decoder of FFmpeg, give other samples for these blocks.

## Differences

- With several threads, the frames are the same as with one. This is not the case of the current `xmf.dll`: its libvpx is built with `CONFIG_MULTITHREAD 0`. When `threads` is more than 1, it runs the workers one after the other, and the loop filter then processes the rows in the wrong order. Streams with several tile columns get slightly wrong samples, which differ from the MD5 of the libvpx test vectors. Compare with the DLL at 1 thread only.
- Frames of more than `DecoderConfig::max_frame_pixels` pixels are refused. libvpx has no such limit.
- After an error in a frame, a packet that only shows an old frame always succeeds here, without giving a frame. libvpx does not give one either, but sometimes returns an error (`VPX_CODEC_UNSUP_BITSTREAM`): the damaged frame has already released the references that it was replacing, and the result depends on whether their buffer was picked again since. Doing the same would mean copying how libvpx counts and assigns its 12 buffers.

# Encoder

`src/encoder` gives the same bytes as libvpx, for everything that `XmfVpxEncoder` can ask for: one pass in real time, constant bitrate, no lookahead, error resilient, profile 0 with 8 bits, screen content.

The reference is libvpx on a processor with AVX2. Its functions for AVX break one kind of tie differently from those in C, when they compare motion vectors: see `best_of_square` in `src/encoder/motion.rs`. The other vector functions that the encoder needs give the same results as those in C, for the values that they can receive.

The packets do not depend on the processor here, but they could depend on the platform, in rare cases: the last bit of the logarithms and powers of floating-point numbers is not specified. The streams are correct anyway.

The output of libvpx does not depend on how long the encoding takes: its VP9 encoder only measures time for statistics, and the presets have a fixed speed. This is different for VP8.

## API

| C | Rust |
| --- | --- |
| `XmfVpxEncoder_Create`, `XmfVpxEncoder_CreateEx` | `Encoder::new` with the settings below |
| `XmfVpxEncoder_EncodeFrame`, then `XmfVpxEncoder_GetEncodedFrame` or `XmfVpxEncoder_GetPacket` | `Encoder::encode`. The packet comes directly, `None` is a dropped frame. |
| `XmfVpxEncoder_Flush` | Nothing to do: the encoder never keeps frames. |
| `VPX_EFLAG_FORCE_KF` | `FrameFlags::force_key_frame` |
| `VP8_EFLAG_NO_REF_LAST`, `_GF`, `_ARF` | `FrameFlags::unused_references` |
| `VP8_EFLAG_NO_UPD_LAST`, `_GF`, `_ARF` | `FrameFlags::kept_references` |
| `VP8_EFLAG_FORCE_GF`, `_ARF` | `FrameFlags::update_golden`, `update_alt_ref` |
| `VP8_EFLAG_NO_UPD_ENTROPY` | No effect on the packets, only on the flags that `XmfVpxFrame_GetFlags` returns: see below. |

`EncoderConfig::new` has the default settings of libvpx. The C layer changes these ones, and has to keep doing so:

| Setting | Value |
| --- | --- |
| `threads` | The one of the caller, between 1 and 8 |
| `tile_columns_log2` | `xmf_vpx_calc_tile_columns_log2`, from `threads` and the width |
| `min_quantizer`, `max_quantizer` | Those of `XmfVpxEncoderQuantizerRange`, if they are set |
| `speed` | `Four` (default), `Six` (sane), `Nine` (best performance) |
| `drop_frame_threshold` | 0 (default), 5 (sane), 10 (best performance) |

`XmfVpxFrame_GetFlags` returns the sum of:

| Flag | When |
| --- | --- |
| `0x1` and `0x10000` | `Packet::is_key_frame` |
| `0x2` (`VPX_FRAME_IS_DROPPABLE`) | `Packet::updated_references` is empty, and the caller gave `VP8_EFLAG_NO_UPD_ENTROPY` |
| `0x20000` | `updated_references.golden` |
| `0x40000` | `updated_references.alt_ref` |

The values of `EncodeError` and `ConfigError` are `VPX_CODEC_INVALID_PARAM` (8), except `OutOfMemory`: `VPX_CODEC_MEM_ERROR` (2). A frame that fails because of this is like a dropped one: the next frames do not depend on it.

## Left out, because no caller can reach it

Two passes, lookahead, alternate reference frames, compound prediction, variable bit rate and constant quality, recoding a frame to reach its size, spatial and temporal layers, resizing and scaled references, segmentation and adaptive quantization, noise estimation and denoising, trellis quantization, tile rows, row threading, blocks smaller than 8x8 in inter frames, frame parameters other than error resilient ones (saved probabilities, vectors of the previous frame), and profiles 1 to 3.

## Behavior kept from libvpx

- The first frame sets the origin of the timestamps, even if it is then refused, unless its duration is zero.
- The timestamps are converted to units of 100 ns and back, which can change them if the unit of the caller is shorter.
- A forced golden or alternate frame also updates the other references that no flag protects.
- With millions of large coefficients in a frame, the estimated costs of the probabilities wrap at 32 bits. The probabilities are then not the best ones, but the stream is correct.
- When a frame is dropped, the references that its flags forbid are also forbidden for the next frame.
- The faster presets keep some state from one block or frame to the next: the threads start each frame with what the last one knew about its last block, and an estimate of a filter starts with what the estimate of the previous filter found out.
- For blocks that are partly outside the frame, the estimate of the intra modes also looks at the samples outside, where libvpx has the prediction of the first inter mode that it tried.
- When a caller forbids the three references for a frame, the stream can become undecodable. Callers should ask for a key frame instead. Such a packet is not always the same as the one of libvpx.

## Differences

- With several threads and tile columns, the loop filter works in the order of the decoders, so that they show what the encoder expects. The one of `xmf.dll` works in another order, for the reason given in "Differences" of the decoder, so the packets are the same only with one thread, or without loss.
- Images with 16-bit samples (`VPX_IMG_FMT_I42016`, `0x902`) are not supported. The decoder gives such images for 10 and 12-bit streams, so the C layer has to refuse them: `VPX_ERROR` with `VPX_CODEC_INVALID_PARAM` (8), as libvpx does for the other formats that it refuses.
- Times that are centuries away from the first one give `TimeOutOfRange`.

# Speed

The vector instructions come from `wide`, and on x86 from `safe_arch` for the averages and the sums of absolute differences of bytes. This crate has no `unsafe`. The baseline is SSE2 on x86-64.

On x86-64 processors that have it, some loops use AVX2, like libvpx. The instructions come from the crate `xmf-vp9-avx2`, which has all the `unsafe` code. It only defines types for the vectors and `Avx2::run`, and all of it is safe to call. The loops are in this crate:

| Loop | Blocks |
| --- | --- |
| Interpolation with eight taps (`codec/interpolate_avx2.rs`) | From 8 columns |
| Loop filter (`codec/edge_filter8.rs`, which has one version for vectors of 16 and of 32 bytes) | Edges of at least 24 samples |
| Squared differences, differences with samples between those of a reference, and sums of absolute differences with four blocks (`encoder/dsp_avx2.rs`) | From 32 columns |

These are the ones that pay on a performance core and do not cost anything on an efficiency core. For smaller blocks, vectors of 32 bytes take as long as those of 16, or longer. All that runs in `Avx2::run` needs `#[inline(always)]`, and cannot have closures that use vectors: the compiler does not use the instructions in functions that it does not inline there. The result would be the same, but much slower.

The feature `avx2` is on by default. Without it, no processor uses these loops. The packets and the samples are the same.

On WebAssembly, `simd128.rs` has the few instructions that `wide` 0.7.33 does lane by lane or does not have, and that the compiler does not find: from 8 to 16 bits, absolute differences, averages and interleaving. With them, the encoder takes 0.81 to 0.93 of the time in Chrome 159. The conversions of the loop filter (`bytes.rs`) stay as they are: these instructions change nothing there.

These are the times relative to the libvpx of `xmf.dll` with the same settings, for videos of 1920 pixels wide: a real recording and a made-up desktop at 1000 kbit/s, and changes of the whole screen and a made-up video at 4000 kbit/s. They come from Rust 1.84 with `codegen-units = 1`, and are the lowest and highest of three runs. "Before" is the version without AVX2 and without the last changes to the decoder.

The first table is for one thread on a performance core of a Core Ultra 9 285HX, where libvpx gains more from its AVX2 versions:

| Content | | Median before | Median | All the frames before | All the frames | 95th percentile before | 95th percentile |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Recording and desktop | Encoder, speed 4 (default) | 0.77 to 0.81 | 0.70 to 0.72 | 0.82 to 0.85 | 0.74 to 0.77 | 0.82 to 0.96 | 0.78 to 0.90 |
| | Encoder, speed 6 (sane) | 0.92 to 0.96 | 0.88 to 0.94 | 0.90 to 0.94 | 0.88 to 0.89 | 0.85 to 0.95 | 0.82 to 0.89 |
| | Encoder, speed 9 (best performance) | 0.83 to 0.96 | 0.81 to 0.91 | 0.87 to 0.89 | 0.84 to 0.85 | 0.74 to 0.91 | 0.69 to 0.87 |
| | Decoder | 0.90 to 1.04 | 0.81 to 0.91 | 0.91 to 1.01 | 0.84 to 0.90 | 0.92 to 1.17 | 0.82 to 1.01 |
| Changes of the whole screen | Encoder, speed 4 | 1.02 | 0.88 to 0.89 | 1.00 to 1.01 | 0.95 to 0.96 | 1.03 to 1.04 | 0.99 |
| | Encoder, speed 6 | 0.94 to 0.95 | 0.87 to 0.88 | 0.90 | 0.85 to 0.87 | 0.82 to 0.86 | 0.81 to 0.85 |
| | Encoder, speed 9 | 0.88 | 0.85 to 0.86 | 0.94 to 0.95 | 0.92 to 0.93 | 1.00 to 1.01 | 0.99 to 1.00 |
| | Decoder | 1.04 to 1.36 | 0.92 to 1.02 | 0.99 to 1.05 | 0.93 to 0.94 | 0.97 to 1.08 | 0.92 to 0.96 |
| Made-up video | Encoder, speed 4 | 1.21 to 1.23 | 0.99 to 1.02 | 1.12 | 1.00 | 1.15 to 1.16 | 1.05 to 1.06 |
| | Encoder, speed 6 | 0.95 to 0.96 | 0.84 | 0.93 | 0.84 | 0.92 to 0.93 | 0.83 to 0.84 |
| | Encoder, speed 9 | 0.96 to 0.97 | 0.91 to 0.93 | 0.91 to 0.92 | 0.88 to 0.89 | 0.95 to 0.96 | 0.91 to 0.93 |
| | Decoder | 0.99 to 1.35 | 0.87 to 0.94 | 0.95 to 1.11 | 0.90 to 0.91 | 0.93 to 1.07 | 0.89 to 0.95 |

This is the same on an efficiency core of this processor:

| Content | | Median before | Median | All the frames before | All the frames | 95th percentile before | 95th percentile |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Recording and desktop | Encoder, speed 4 (default) | 0.71 to 0.75 | 0.69 to 0.72 | 0.77 to 0.80 | 0.74 to 0.78 | 0.76 to 0.89 | 0.75 to 0.88 |
| | Encoder, speed 6 (sane) | 0.83 to 0.87 | 0.81 to 0.87 | 0.83 to 0.84 | 0.82 to 0.84 | 0.79 to 0.86 | 0.79 to 0.85 |
| | Encoder, speed 9 (best performance) | 0.77 to 0.86 | 0.77 to 0.85 | 0.80 to 0.81 | 0.80 | 0.81 to 0.86 | 0.81 to 0.84 |
| | Decoder | 0.80 to 0.92 | 0.75 to 0.88 | 0.85 to 0.92 | 0.81 to 0.86 | 0.83 to 1.10 | 0.83 to 1.01 |
| Changes of the whole screen | Encoder, speed 4 | 0.91 to 0.93 | 0.87 | 0.96 | 0.93 | 1.00 to 1.01 | 0.98 |
| | Encoder, speed 6 | 0.90 to 0.91 | 0.89 to 0.90 | 0.91 | 0.90 to 0.91 | 0.89 to 0.92 | 0.87 to 0.91 |
| | Encoder, speed 9 | 0.85 | 0.85 to 0.86 | 0.94 | 0.95 | 1.05 to 1.06 | 1.05 to 1.07 |
| | Decoder | 0.93 to 1.09 | 0.91 to 1.00 | 0.97 to 1.01 | 0.93 to 0.97 | 0.99 to 1.03 | 0.97 to 0.99 |
| Made-up video | Encoder, speed 4 | 1.03 to 1.05 | 0.98 to 0.99 | 1.02 to 1.03 | 0.98 to 0.99 | 1.07 to 1.08 | 1.04 to 1.05 |
| | Encoder, speed 6 | 0.85 | 0.83 to 0.85 | 0.87 to 0.88 | 0.85 to 0.86 | 0.88 to 0.92 | 0.87 to 0.88 |
| | Encoder, speed 9 | 0.87 to 0.90 | 0.88 to 0.91 | 0.89 | 0.89 | 0.94 to 0.97 | 0.92 to 0.95 |
| | Decoder | 0.96 to 1.10 | 0.94 to 1.02 | 0.95 to 0.99 | 0.91 to 0.95 | 0.95 to 1.00 | 0.94 to 0.97 |

The recording has 60 frames there. Over all its 579 frames, with more changes and in one run, these are the times of all the frames for speeds 4, 6 and 9 of the encoder:

| | Encoder | Decoder |
| --- | --- | --- |
| Performance core | 0.75, 0.90, 0.87 | 0.90, 0.92, 0.91 |
| Efficiency core | 0.75, 0.86, 0.83 | 0.87, 0.88, 0.89 |

For these 579 frames on a performance core, the encoder takes about 23, 7 and 5 ms per frame, and the decoder about 2 ms.

The workers of `xmf.dll` run one after the other, so several threads do not make it much faster. Here, the encoder and the decoder share the tile columns between threads:

| Median frame | 2 threads before | 2 threads | 4 threads before | 4 threads | 8 threads before | 8 threads |
| --- | --- | --- | --- | --- | --- | --- |
| Encoder, recording and desktop | 0.43 to 0.84 | 0.39 to 0.82 | 0.30 to 0.73 | 0.28 to 0.69 | 0.31 to 0.72 | 0.28 to 0.69 |
| Encoder, whole screen and video | 0.56 to 0.85 | 0.54 to 0.85 | 0.40 to 0.61 | 0.33 to 0.53 | 0.39 to 0.61 | 0.33 to 0.58 |
| Decoder, recording and desktop | 0.77 to 0.98 | 0.71 to 0.93 | 0.56 to 0.66 | 0.52 to 0.62 | 0.52 to 0.64 | 0.49 to 0.61 |
| Decoder, whole screen and video | 0.68 to 0.96 | 0.62 to 0.79 | 0.47 to 0.78 | 0.41 to 0.66 | 0.46 to 0.72 | 0.41 to 0.64 |

The encoder at speed 4 takes as long as libvpx for the video, where most of the time is in the exact comparison of blocks between samples. The decoder takes about as long as libvpx for the slowest frames of the desktop, which scroll and have many small blocks, and for the median frame when the whole screen changes. Without AVX2, it takes up to a tenth longer than libvpx, which uses it, for the video.

The decoder looks for motion vectors only as far as the mode of a block needs, and keeps the two components of a vector in one value. Small values that are written one after the other and then read together make the processor wait.

With one thread, the decoder filters a row of superblocks once the next one is decoded, while its samples are still in the caches of the processor. With several threads, it decodes the tile columns separately, then puts them together and filters them row by row.

Rust 1.82 compiles some loops over the smallest and largest of the differences of bytes to wrong code in release builds. `difference_range` in `src/encoder/dsp.rs` uses explicit vectors because of this, and a test checks it.

The decoder keeps 8-bit frames as bytes and the others as 16-bit words: `codec/sample.rs` has what differs, `codec/interpolate8.rs` and `codec/interpolate_avx2.rs` are the interpolation of bytes, and the rest is generic. The encoder uses the same intra prediction, interpolation, loop filter of an edge and inverse transforms.

# Tests

`cargo test` uses the small streams of `tests/data`, and compares the encoder and the transforms with hashes of the output of libvpx for made-up pictures. The other tests are ignored, because each needs a variable. `cargo test -- --include-ignored` runs them all:

- `XMF_REFERENCE_LIBRARY`: path of an `xmf.dll` that uses libvpx, to compare both decoders on valid and damaged packets, and both encoders with the three presets.
- `XMF_VP9_VECTORS`: folder of the libvpx test vectors, see `tests/decoding/main.rs`.

On a processor with AVX2, all the tests should also run with `--no-default-features`. They then use the other loops, like the processors without it.
