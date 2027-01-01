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

`src/encoder` gives the same bytes as libvpx, for everything that `XmfVpxEncoder` can ask for: one pass in real time, constant bitrate, no lookahead, error resilient, profile 0 with 8 bits, screen content. It can also write 4:4:4 in profile 1: see "Full color".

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

The defaults of `color_space` and `color_range` are those of libvpx: unknown, and the limited range.

`XmfVpxFrame_GetFlags` returns the sum of:

| Flag | When |
| --- | --- |
| `0x1` and `0x10000` | `Packet::is_key_frame` |
| `0x2` (`VPX_FRAME_IS_DROPPABLE`) | `Packet::updated_references` is empty, and the caller gave `VP8_EFLAG_NO_UPD_ENTROPY` |
| `0x20000` | `updated_references.golden` |
| `0x40000` | `updated_references.alt_ref` |

The values of `EncodeError` and `ConfigError` are `VPX_CODEC_INVALID_PARAM` (8), except `OutOfMemory`: `VPX_CODEC_MEM_ERROR` (2). A frame that fails because of this is like a dropped one: the next frames do not depend on it.

## Left out, because no caller can reach it

Two passes, lookahead, alternate reference frames, compound prediction, variable bit rate and constant quality, recoding a frame to reach its size, spatial and temporal layers, resizing and scaled references, segmentation and adaptive quantization, noise estimation and denoising, trellis quantization, tile rows, row threading, blocks smaller than 8x8 in inter frames, frame parameters other than error resilient ones (saved probabilities, vectors of the previous frame), 4:2:2, 4:4:0, and more than 8 bits.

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

## Full color

With `chroma_format` set to `ChromaFormat::I444`, the encoder takes 4:4:4 images and writes streams of profile 1. The text of a screen then keeps its colors. The default is 4:2:0, with the same packets as before.

`xmf.dll` refuses such images, so the reference is libvpx 1.10.0 itself, with the settings of `XmfVpxEncoder.c`, `g_profile` set to 1 and `VPX_IMG_FMT_I444`. In 4:2:0, this reference gives the same packets as `xmf.dll`. In 4:4:4, it gives the same ones as this encoder, except for the differences above. The hashes of the test `full_color_matches_libvpx` come from it.

What is different from 4:2:0:

- The chroma has the size of the luma for the prediction, the motion vectors, the contexts and the borders.
- The transforms of the chroma have the size of those of the luma. In blocks smaller than 8x8, each chroma plane has four of 4x4 samples.
- The key frames have three more bits after the color space: the subsampling, and a reserved one.

There are twice as many samples as in 4:2:0. On 1920x1080 pictures of made-up colored text at 2000 kbit/s, with one thread, this takes:

| Speed | Encode, performance core | Encode, efficiency core | Decode, both cores |
| --- | --- | --- | --- |
| 4 | +41% | +38% | +38% to +40% |
| 6 | +69% | +69% | +59% to +60% |
| 9 | +49% | +43% | +58% to +68% |

The packets are 9% to 33% larger, as the bitrate does not limit such pictures much. The time of 4:2:0 did not change.

# Threads

An encoder and a decoder each have their own threads, from the crate `xmf-threads`, which VP8 also uses. They start with the first frame that has several tile columns, and sleep between the frames. To start new threads for each frame would take 0.1 to 0.2 ms.

- `rayon-core` gives them their work. It needs Rust 1.80, while most of the other crates support 1.74.
- When an encoder or a decoder is dropped, it waits until its threads end, so that the library can be unloaded after that. `rayon-core` alone would not wait. For this reason, one must not be dropped in `DllMain`: there, Windows does not let a thread end, and it would wait forever.
- In a process that `fork` makes, there is only the thread that called it. The encoders and decoders of the first process then work on the calling thread.
- When some of the threads cannot start, those that did share the work with the calling thread. Without any, as in a browser, the calling thread does all of it.

These crates come with it, and all of them have `unsafe` code:

| Crate | Use |
| --- | --- |
| `rayon-core` | Threads that sleep, and wake up when there is work |
| `crossbeam-deque` | Queue of the work of each thread, from which the others take some |
| `crossbeam-epoch` | Frees the memory of these queues once no thread uses it |
| `crossbeam-utils` | Shared code of the two others |

# Speed

The vector instructions come from `wide`, and on x86 from `safe_arch` for the averages and the sums of absolute differences of bytes. This crate has no `unsafe`. The baseline is SSE2 on x86-64.

On x86-64 processors that have it, some loops use AVX2, like libvpx. The instructions come from the crate `xmf-vp9-avx2`, which has all the `unsafe` code. It only defines types for the vectors and `Avx2::run`, and all of it is safe to call. The loops are in this crate:

| Loop | Blocks |
| --- | --- |
| Interpolation with eight taps (`codec/interpolate_avx2.rs`) | All |
| Loop filter (`codec/edge_filter8.rs`, which has one version for vectors of 16 and of 32 bytes) | Edges of at least 24 samples |
| Squared differences, differences with samples between those of a reference, and sums of absolute differences with four blocks (`encoder/dsp_avx2.rs`) | From 32 columns |
| Quantizers, and the error of the coefficients (`encoder/quantize_avx2.rs`, `encoder/dsp_avx2.rs`) | Transforms from 8x8 |
| Cosine transforms, both ways (`codec/transform8_avx2.rs`, `encoder/forward_avx2.rs`) | 16x16 and 32x32 |

These are the ones that pay on a performance core and do not cost anything on an efficiency core. For smaller blocks, the loops of the encoder take as long with vectors of 32 bytes as with those of 16, or longer. The interpolation puts two rows in a vector where a block is narrow. All that runs in `Avx2::run` needs `#[inline(always)]`, including the closures that use vectors: the compiler does not use the instructions in functions that it does not inline there. The result would be the same, but much slower. The names of the functions in a program show it: none should start with `core::core_arch::x86::avx2`.

The cosine transforms have one version of the code for both sizes of vectors, which is generic over `Vector` (`lanes.rs`). When at most eight rows of an inverse transform have coefficients, which is common, the rows take vectors of 16 bytes and the columns those of 32.

The feature `avx2` is on by default. Without it, no processor uses these loops. The packets and the samples are the same.

On WebAssembly, `simd128.rs` has the few instructions that `wide` 0.7.33 does lane by lane or does not have, and that the compiler does not find: from 8 to 16 bits, absolute differences, averages and interleaving. With them, the encoder takes 0.81 to 0.93 of the time in Chrome 159. The conversions of the loop filter (`bytes.rs`) stay as they are: these instructions change nothing there.

These are the times relative to the libvpx of `xmf.dll` with the same settings, for videos of 1920 pixels wide: a real recording and a made-up desktop at 1000 kbit/s, and changes of the whole screen and a made-up video at 4000 kbit/s. Each decoder decodes the whole stream on its own. The times come from Rust 1.84 with `codegen-units = 1`, and are the lowest and highest of three runs. "Before" is the version without AVX2 and without the last changes to the decoder.

The first table is for one thread on a performance core of a Core Ultra 9 285HX, where libvpx gains more from its AVX2 versions:

| Content | | Median before | Median | All the frames before | All the frames | 95th percentile before | 95th percentile |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Recording and desktop | Encoder, speed 4 (default) | 0.76 to 0.81 | 0.68 to 0.71 | 0.82 to 0.85 | 0.73 to 0.77 | 0.81 to 0.94 | 0.76 to 0.91 |
| | Encoder, speed 6 (sane) | 0.94 to 0.97 | 0.91 to 0.94 | 0.90 to 0.94 | 0.87 to 0.90 | 0.86 to 0.94 | 0.83 to 0.89 |
| | Encoder, speed 9 (best performance) | 0.86 to 0.95 | 0.80 to 0.92 | 0.87 to 0.89 | 0.83 to 0.86 | 0.76 to 0.89 | 0.72 to 0.89 |
| | Decoder | 0.88 to 1.05 | 0.79 to 0.86 | 0.91 to 1.01 | 0.81 to 0.86 | 0.95 to 1.18 | 0.80 to 0.96 |
| Changes of the whole screen | Encoder, speed 4 | 1.01 to 1.03 | 0.87 to 0.88 | 1.00 to 1.01 | 0.93 to 0.94 | 1.03 to 1.04 | 0.96 to 0.97 |
| | Encoder, speed 6 | 0.93 to 0.94 | 0.86 to 0.88 | 0.88 to 0.89 | 0.84 to 0.86 | 0.82 to 0.84 | 0.79 to 0.81 |
| | Encoder, speed 9 | 0.89 | 0.87 to 0.88 | 0.94 | 0.93 | 1.00 to 1.01 | 0.99 to 1.00 |
| | Decoder | 1.02 to 1.37 | 0.87 to 0.91 | 0.98 to 1.05 | 0.89 to 0.92 | 0.97 to 1.06 | 0.90 to 0.95 |
| Made-up video | Encoder, speed 4 | 1.20 to 1.22 | 0.98 to 0.99 | 1.12 | 0.99 to 1.00 | 1.16 to 1.17 | 1.04 to 1.06 |
| | Encoder, speed 6 | 0.96 to 1.00 | 0.82 to 0.85 | 0.93 | 0.84 | 0.92 to 0.93 | 0.83 to 0.85 |
| | Encoder, speed 9 | 0.96 to 0.98 | 0.92 to 0.93 | 0.91 to 0.92 | 0.89 to 0.90 | 0.94 to 1.05 | 0.92 to 0.94 |
| | Decoder | 0.98 to 1.35 | 0.82 to 0.92 | 0.95 to 1.12 | 0.87 to 0.90 | 0.95 to 1.08 | 0.89 to 0.93 |

This is the same on an efficiency core of this processor, where the decoder has only one run:

| Content | | Median before | Median | All the frames before | All the frames | 95th percentile before | 95th percentile |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Recording and desktop | Encoder, speed 4 (default) | 0.71 to 0.76 | 0.68 to 0.73 | 0.77 to 0.80 | 0.74 to 0.77 | 0.77 to 0.93 | 0.75 to 0.91 |
| | Encoder, speed 6 (sane) | 0.81 to 0.89 | 0.81 to 0.88 | 0.82 to 0.84 | 0.83 to 0.85 | 0.79 to 0.85 | 0.79 to 0.85 |
| | Encoder, speed 9 (best performance) | 0.77 to 0.84 | 0.76 to 0.85 | 0.79 to 0.81 | 0.81 | 0.82 to 0.85 | 0.82 to 0.85 |
| | Decoder | 0.84 to 0.93 | 0.75 to 0.84 | 0.85 to 0.93 | 0.80 to 0.83 | 0.91 to 1.13 | 0.82 to 0.96 |
| Changes of the whole screen | Encoder, speed 4 | 0.91 | 0.85 to 0.86 | 0.95 to 0.97 | 0.91 to 0.92 | 1.00 to 1.02 | 0.94 to 0.96 |
| | Encoder, speed 6 | 0.91 to 0.93 | 0.87 to 0.88 | 0.91 | 0.89 to 0.90 | 0.91 to 0.93 | 0.89 |
| | Encoder, speed 9 | 0.85 | 0.86 to 0.87 | 0.94 to 0.95 | 0.95 to 0.96 | 1.04 to 1.05 | 1.05 to 1.07 |
| | Decoder | 0.98 to 1.14 | 0.89 to 0.92 | 0.98 to 1.02 | 0.90 to 0.94 | 0.98 to 1.02 | 0.95 to 0.97 |
| Made-up video | Encoder, speed 4 | 1.03 to 1.04 | 0.94 | 0.99 to 1.01 | 0.94 to 0.96 | 1.07 to 1.09 | 1.02 to 1.04 |
| | Encoder, speed 6 | 0.83 to 0.86 | 0.80 to 0.84 | 0.87 | 0.84 to 0.85 | 0.88 to 0.89 | 0.86 to 0.88 |
| | Encoder, speed 9 | 0.87 to 0.88 | 0.87 to 0.91 | 0.88 to 0.89 | 0.90 to 0.91 | 0.93 to 0.94 | 0.96 to 1.00 |
| | Decoder | 0.94 to 1.10 | 0.85 to 0.92 | 0.96 to 1.00 | 0.86 to 0.94 | 0.97 to 1.01 | 0.89 to 0.97 |

The recording has 60 frames there. Over all its 579 frames, with more changes, these are the times of all the frames for speeds 4, 6 and 9 of the encoder. They come from one run, and from three for the decoder on the efficiency core:

| | Encoder | Decoder |
| --- | --- | --- |
| Performance core | 0.72, 0.90, 0.88 | 0.88, 0.88, 0.89 |
| Efficiency core | 0.75, 0.86, 0.84 | 0.81 to 0.87, 0.85 to 0.88, 0.80 to 0.86 |

The decoder is also measured with other videos of 1920x1080, in three runs on the performance core and one on the efficiency core. The film and its tiles are test vectors of libvpx: `vp90-2-02-size-lf-1920x1080`, `vp90-2-08-tile_1x2` and `vp90-2-08-tile-4x4`.

| | Content | Median before | Median | All the frames before | All the frames | 95th percentile before | 95th percentile |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Performance core | Recording, 240 frames with more changes | 1.09 to 1.19 | 0.91 to 0.93 | 1.08 to 1.18 | 0.91 to 0.93 | 1.09 to 1.24 | 0.94 to 0.99 |
| | Recording, only some of the frames | 1.02 to 1.15 | 0.89 to 0.97 | 1.01 to 1.12 | 0.89 to 0.94 | 0.99 to 1.14 | 0.92 to 0.98 |
| | Film | 1.36 to 1.38 | 0.97 to 0.99 | 1.29 | 0.95 to 0.97 | 1.06 to 1.07 | 0.92 to 0.94 |
| | Film in several tiles | 1.27 to 1.43 | 0.91 to 0.94 | 1.21 to 1.33 | 0.90 to 0.91 | 1.14 to 1.30 | 0.84 to 0.89 |
| Efficiency core | Recording, 240 frames with more changes | 1.01 to 1.09 | 0.89 to 0.90 | 1.02 to 1.10 | 0.90 to 0.92 | 1.06 to 1.17 | 0.96 to 0.98 |
| | Recording, only some of the frames | 1.00 to 1.02 | 0.90 to 0.95 | 0.99 to 1.05 | 0.90 to 0.93 | 1.01 to 1.09 | 0.94 to 0.98 |
| | Film | 1.20 | 0.97 | 1.15 | 0.95 | 1.02 | 0.93 |
| | Film in several tiles | 1.09 to 1.14 | 0.85 to 0.94 | 1.08 to 1.10 | 0.89 to 0.91 | 1.05 to 1.09 | 0.88 to 0.91 |

For these 579 frames on a performance core, the encoder takes about 23, 7 and 5 ms per frame, and the decoder about 2 ms.

The encoder then got the quantizers and the larger transforms with AVX2, which are not in these tables. At speed 4 on the performance core, all the frames take 8% less time for the made-up video, 6% less for the recording, and 4% less for the changes of the whole screen. The other speeds, the decoder and the efficiency core take as long as before, up to the noise.

The workers of `xmf.dll` run one after the other, so several threads do not make it much faster. Here, the encoder and the decoder share the tile columns between threads:

| Median frame | 2 threads before | 2 threads | 4 threads before | 4 threads | 8 threads before | 8 threads |
| --- | --- | --- | --- | --- | --- | --- |
| Encoder, recording and desktop | 0.42 to 0.80 | 0.39 to 0.73 | 0.28 to 0.72 | 0.24 to 0.65 | 0.28 to 0.69 | 0.26 to 0.57 |
| Encoder, whole screen and video | 0.50 to 1.06 | 0.47 to 0.85 | 0.30 to 0.57 | 0.26 to 0.47 | 0.32 to 0.49 | 0.27 to 0.49 |
| Decoder, recording and desktop | 0.80 to 1.09 | 0.64 to 0.84 | 0.44 to 1.02 | 0.33 to 0.60 | 0.50 to 0.93 | 0.33 to 0.65 |
| Decoder, whole screen and video | 0.63 to 1.11 | 0.54 to 0.84 | 0.40 to 0.78 | 0.31 to 0.61 | 0.42 to 0.72 | 0.31 to 0.51 |

Without AVX2, this is the decoder with one thread, still relative to a libvpx that uses it. On the performance core, it is slower than libvpx for the film, the made-up video and the recording with more changes:

| | Content | Median before | Median | All the frames before | All the frames | 95th percentile before | 95th percentile |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Performance core | Recording and desktop | 0.89 to 1.06 | 0.91 to 1.06 | 0.91 to 1.01 | 0.89 to 1.03 | 0.95 to 1.18 | 0.91 to 1.05 |
| | Changes of the whole screen | 1.04 to 1.39 | 0.99 to 1.35 | 0.98 to 1.05 | 0.96 to 1.01 | 0.97 to 1.05 | 0.94 to 0.98 |
| | Made-up video | 0.96 to 1.33 | 0.94 to 1.36 | 0.95 to 1.12 | 0.94 to 1.12 | 0.95 to 1.07 | 0.92 to 1.06 |
| | Recording, 240 frames with more changes | 1.10 to 1.21 | 1.08 to 1.13 | 1.08 to 1.19 | 1.07 to 1.11 | 1.10 to 1.25 | 1.07 to 1.13 |
| | Recording, only some of the frames | 1.03 to 1.20 | 0.99 to 1.13 | 1.02 to 1.13 | 0.99 to 1.06 | 1.01 to 1.14 | 0.98 to 1.07 |
| | Film | 1.32 to 1.40 | 1.27 to 1.30 | 1.27 to 1.29 | 1.22 to 1.24 | 1.04 to 1.08 | 1.01 to 1.06 |
| | Film in several tiles | 1.25 to 1.42 | 1.21 to 1.42 | 1.21 to 1.33 | 1.15 to 1.30 | 1.16 to 1.29 | 1.11 to 1.26 |
| Efficiency core | Recording and desktop | 0.82 to 0.92 | 0.80 to 0.91 | 0.87 to 0.94 | 0.83 to 0.89 | 0.93 to 1.16 | 0.87 to 1.00 |
| | Changes of the whole screen | 0.93 to 1.12 | 0.92 to 1.07 | 0.98 to 1.01 | 0.94 to 0.98 | 0.99 to 1.02 | 0.96 to 0.99 |
| | Made-up video | 0.94 to 1.07 | 0.98 to 1.10 | 0.95 to 1.00 | 0.94 to 1.01 | 0.96 to 1.00 | 0.96 to 1.03 |
| | Recording, 240 frames with more changes | 1.01 to 1.07 | 0.96 to 1.00 | 1.02 to 1.09 | 0.97 to 1.00 | 1.05 to 1.16 | 0.99 to 1.05 |
| | Recording, only some of the frames | 1.01 to 1.03 | 0.95 to 0.98 | 0.99 to 1.05 | 0.95 to 0.98 | 1.00 to 1.10 | 0.96 to 1.01 |
| | Film | 1.20 | 1.12 | 1.15 | 1.08 | 1.03 | 0.99 |
| | Film in several tiles | 1.12 to 1.13 | 1.06 to 1.07 | 1.09 to 1.10 | 1.03 to 1.06 | 1.05 to 1.06 | 1.00 to 1.03 |

The encoder at speed 4 is the closest to libvpx for the video, where most of the time is in the exact comparison of blocks between samples. With AVX2, the decoder is the closest to libvpx for the film and for the slowest frames of the recording. In these frames, most of the time is in the loop filter, the interpolation and the coefficients.

The decoder looks for motion vectors only as far as the mode of a block needs, and keeps the two components of a vector in one value. Small values that are written one after the other and then read together make the processor wait. The decoder predicts all the planes of a block before it adds the residual, and reads the symbols of a tree with a branch for each bit, since the processor often predicts them.

The loop filter does nothing where all the samples across an edge are equal, which is common in recordings of a screen. It has one version of the code for vectors of 16 and of 32 bytes: with 16, there is no second half of the rows to load.

With one thread, the decoder filters a row of superblocks once the next one is decoded, while its samples are still in the caches of the processor. With several threads, it decodes the tile columns separately, then puts them together and filters them row by row.

Rust 1.82 compiles some loops over the smallest and largest of the differences of bytes to wrong code in release builds. `difference_range` in `src/encoder/dsp.rs` uses explicit vectors because of this, and a test checks it.

The decoder keeps 8-bit frames as bytes and the others as 16-bit words: `codec/sample.rs` has what differs, `codec/interpolate8.rs` and `codec/interpolate_avx2.rs` are the interpolation of bytes, and the rest is generic. The encoder uses the same intra prediction, interpolation, loop filter of an edge and inverse transforms.

# Tests

`cargo test` uses the small streams of `tests/data`, and compares the encoder and the transforms with hashes of the output of libvpx for made-up pictures. The other tests are ignored, because each needs a variable. `cargo test -- --include-ignored` runs them all:

- `XMF_REFERENCE_LIBRARY`: path of an `xmf.dll` that uses libvpx, to compare both decoders on valid and damaged packets, and both encoders with the three presets.
- `XMF_VP9_VECTORS`: folder of the libvpx test vectors, see `tests/decoding/main.rs`.

On a processor with AVX2, all the tests should also run with `--no-default-features`. They then use the other loops, like the processors without it.
