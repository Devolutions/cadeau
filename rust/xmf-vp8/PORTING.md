# Porting notes

How this crate replaces libvpx 1.10.0 behind `XmfVpxDecoder`, `XmfVpxImage`, `XmfVpxEncoder` and the recorder (`XmfWebM.cpp`), for VP8.

It is a translation of the C code of libvpx, without its assembly. No other VP8 implementation was used.

## Decoder

### API

| C | Rust |
| --- | --- |
| `XmfVpxDecoder_Create` | `Decoder::new`. It cannot fail. The `w` and `h` of the configuration are not needed: libvpx ignores them for VP8. `threads` is `DecoderConfig::threads`, which `xmf.dll` ignores: its libvpx has no threads. |
| `XmfVpxDecoder_Decode` | `Decoder::decode` |
| `XmfVpxDecoder_GetNextFrame` | `Decoder::next_frame`. `None` is `NO_FRAME_AVAILABLE`. |
| `XmfVpxDecoder_Destroy` | `Drop` |
| `XmfVpxImage_GetWidth`, `GetHeight` | `Frame::width`, `Frame::height` |
| `XmfVpxImage_GetPlane`, `GetStride` | `Plane::data`, `Plane::stride`. There are bytes between the rows, as with libvpx. |

VP8 only has 8-bit 4:2:0 frames, so that `Frame` has no accessor for what never changes. `XmfVpxImage_GetFormat` must return `0x102` (`VPX_IMG_FMT_I420`), `XmfVpxImage_GetColorSpace` 0 (`VPX_CS_UNKNOWN`) and `XmfVpxImage_GetColorRange` 0 (`VPX_CR_STUDIO_RANGE`), as libvpx does.

A `Frame` is valid until the next call to `decode`, as with libvpx. Clone it to keep it longer.

### Errors

`decode` fails for the same packets as libvpx, except above the size limit. These codes are the closest for `XmfVpxDecoderError`:

| `DecodeError` | C |
| --- | --- |
| `EmptyPacket` | Return -1 and keep the last error |
| `Unsupported` | `VPX_CODEC_UNSUP_BITSTREAM` (5) |
| `Corrupt` | `VPX_CODEC_CORRUPT_FRAME` (7) |
| `KeyFrameRequired` | `VPX_CODEC_UNSUP_BITSTREAM` (5) before the first start of a key frame, then `VPX_CODEC_ERROR` (1) |
| `FrameTooLarge`, `OutOfMemory` | `VPX_CODEC_MEM_ERROR` (2) |

### Behavior kept from libvpx

- After an error, the next packets are decoded with what was decoded before. Nothing waits for the next key frame, unlike VP9.
- Only the first key frame must be complete. Later, data that ends too early is read as if zeros followed, without an error. A macroblock whose partition has no data left has no residual.
- A frame that was not taken before an error is still given by `next_frame` after it.
- The first partition can go past its size, until the end of the packet.
- The copy flag 3 for a reference frame, which the format does not define, takes the first buffer. The frame is decoded but not shown.
- In profile 3, the chroma of a macroblock is not predicted if its vector goes too far out of the frame once rounded to whole pixels. The samples stay those of an older frame. No encoder makes such vectors.
- The sums of the inverse transforms wrap at 16 bits, as in the assembly of libvpx. This only happens in damaged streams.
- The color space bit, the clamping bit and the scaling bits of key frames are ignored.

### Differences

- New buffers are zeroed, and can be shown after a key frame of another size that gives an error, or in the case of profile 3 above.
- Frames of more than `DecoderConfig::max_frame_pixels` pixels are refused, and the decoder then waits for a key frame. libvpx has no such limit.
- So are key frames with a new size of more than 35,651,584 pixels in a packet that is too short to be complete.

### Pictures

`decode_key_frame` is for WebP pictures (`xmf-webp`). It decodes a key frame without a `Decoder`, and gives its rows before the next ones are decoded. It is as strict as libwebp 1.6.0, where libvpx reads on after the end of the data.

### Left out

What `XmfVpxDecoder` cannot reach: post-processing, error concealment, decryption, input by fragments, access to the reference frames.

## Encoder

### Pictures

`encode_key_frame` is for WebP pictures (`xmf-webp`). It makes the first frame of an `Encoder` at speed 4 with a fixed quantizer, which can be any of the 128 of the format, and with one frame buffer instead of four. It does not write the segments that only the background refresh of the next frames needs.

### API

| C | Rust |
| --- | --- |
| `XmfVpxEncoder_Create`, `XmfVpxEncoder_CreateEx`, `XmfWebM_Init` | `Encoder::new` with the settings below |
| `vpx_codec_encode` with an image | `Encoder::encode`. The packet comes directly, `None` is a dropped frame. |
| `vpx_codec_encode` without an image | Nothing to do: the encoder never keeps frames. The recorder does this at the end, after `VP8_SET_REFERENCE`, and neither changes its output. |
| `VPX_EFLAG_FORCE_KF` | `FrameFlags::force_key_frame` |
| `VP8_EFLAG_NO_REF_LAST`, `_GF`, `_ARF` | `FrameFlags::unused_references` |
| `VP8_EFLAG_NO_UPD_LAST`, `_GF`, `_ARF` | `FrameFlags::kept_references` |
| `VP8_EFLAG_FORCE_GF`, `_ARF` | `FrameFlags::update_golden`, `update_alt_ref` |
| `VP8_EFLAG_NO_UPD_ENTROPY` | Nothing to do: frames never change the probabilities of the next ones, because the encoder is error resilient. |

`EncoderConfig::new` has the default settings of libvpx. The callers change these ones:

| Setting | Recorder | Preset default | Preset sane | Preset best performance |
| --- | --- | --- | --- | --- |
| `timebase` | 1/1000 | from the caller | from the caller | from the caller |
| `rate_control` | `Vbr` | `Cbr` | `Cbr` | `Cbr` |
| `max_key_frame_interval` | 128 | 9999 | 9999 | 9999 |
| `drop_frame_threshold` | 0 | 0 | 5 | 10 |
| `speed` | `Automatic(0)` | `Automatic(6)` | `Automatic(8)` | `Automatic(12)` |
| `screen_content` | `Off` | `On` | `On` | `LimitOvershoot` |

`threads` is 1 for the recorder. For the presets, it is the one of the caller, between 1 and 8. `xmf.dll` ignores it for VP8.

A positive `cpu_used` is `Speed::Automatic`, and a negative one is `Speed::Fixed` with the opposite value.

The values of `EncodeError` are `VPX_CODEC_INVALID_PARAM` (8), except `TooManyModeBits`: `VPX_CODEC_ERROR` (1). The `ConfigError`s are `VPX_CODEC_INVALID_PARAM` too. In both, `OutOfMemory` is `VPX_CODEC_MEM_ERROR` (2).

`XmfVpxFrame_GetFlags` returns the sum of:

| Flag | When |
| --- | --- |
| `0x1` and `0x10000` | `Packet::is_key_frame` |
| `0x2` (`VPX_FRAME_IS_DROPPABLE`) | `Packet::updated_references` is empty |
| `0x20000` | `updated_references.golden` |
| `0x40000` | `updated_references.alt_ref` |

### Repeatability

With `Speed::Fixed`, the packets are always those of libvpx. With `Speed::Automatic`, which all callers use, the speed depends on the measured time, so that two runs of libvpx differ too. `Encoder::with_clock` replaces the clock, and the packets are then those of libvpx with the same clock.

The real-time mode only uses the speeds from 4 to 16.

### Behavior kept from libvpx

- The first frame sets the origin of the timestamps, even if it is then refused, unless its duration is zero.
- The timestamps are converted to units of 100 ns and back, which can change them a little.
- A forced golden or alternate frame also updates the other references that no flag protects.
- When a frame is dropped, what its flags say about the references applies to the next frame.
- With a bitrate of 0, the encoder can be created. All frames are then dropped, and only their duration is checked.
- The arithmetic wraps where libvpx relies on it. The levels of the buffer are 32-bit numbers of bits, which overflow from about 9 Mbit/s with `Vbr` and 358 Mbit/s with `Cbr`. The sizes of the frames then no longer follow the bitrate.
- When frames last more than one second, the estimated frame rate can be infinite. Conversions to integers then give the lowest integer, as on x86.

### Differences

- All values of the static threshold are accepted. No function of XMF sets this threshold.
- Times that would overflow the conversions give `TimeOutOfRange`. libvpx computes with overflows, or accepts some of them. The limit is about 100 times lower than the overflow of libvpx, which only matters for timebases with a very large denominator that has few common factors with 10,000,000: about 9 seconds for 1/999999937. It is 292 years for 1/1000.
- For frames of at most 16 rows, the choice of the filter level in libvpx reads rows that it did not initialize. They are zeros here.

- Motion vectors are at most 4095 pixels long, so that they fit in 16 bits after the search between the pixels.
- The first partition of a frame has at most 524,287 bytes, because its size has 19 bits. A frame that needs more, which is only possible from about 8192x4352 pixels with fine details everywhere, is encoded again without the modes of 4x4 blocks, then with only the cheapest mode. If that is still too large, `encode` returns `TooManyModeBits`, and the frame changes nothing for the next ones.

### Left out

What no caller can reach:

- two passes, the good and best quality modes, constant quality;
- the speeds from 1 to 3, with their rate-distortion search, split vectors, full search, regular quantizer and trellis;
- frames kept for later: lag, automatic alternate frames and their temporal filter;
- streams without error resilience, with their adaptive probabilities, automatic golden frames and second encoding of a frame;
- temporal layers, internal resizing, regions of interest, active maps, noise reduction, several token partitions;
- changes of the configuration after the creation, and internal statistics.

## Threads

`EncoderConfig::threads` and `DecoderConfig::threads` are 1 by default. With more, the packets and the samples are the same as with one thread, so the packets are still those of libvpx. Only the speed that `Speed::Automatic` chooses can change, since it depends on the measured time. libvpx makes one more token partition for each thread, and its packets change. This crate always makes a single one.

There is at most one thread for every 300 macroblocks, and at most 8. So pictures of fewer than 600 macroblocks, about 480 × 320 pixels, use one: starting the others would take longer than they save. The threads of a codec sleep between the frames, and stop with it. They come from the crate `xmf-threads`, which VP9 also uses. The `PORTING.md` of `xmf-vp9` has the details. Without threads, as in a browser, the calling thread does everything.

The threads process rows of macroblocks, each a little behind the row above (`common/wavefront.rs`). There is no `unsafe`: each row is processed in a small buffer, then copied to the frame.

- **Modes and residuals in the encoder** (`encoder/mb_encoder.rs`). The choice of a mode depends on thresholds and counters that change after each macroblock, in the order of the frame. A row thus starts with a guess, and remembers the results of its tests. When the row above is complete, the real values are known. The few macroblocks for which a test has another result are encoded again, as well as those whose neighbors changed. The rest of the row does not need a guess.
- **Loop filter in the encoder** (`encoder/filter_threads.rs`): the rows are filtered with each level to compare, then with the chosen one. Meanwhile, one thread writes the coefficients, and another one the modes.
- **Decoder** (`decoder/threads.rs`). The modes are read in order, and so are the coefficients: at most one thread reads each of them. The other threads predict and filter the rows that are ready. With many coefficients, reading them takes most of the time, and more threads do not help.

With a single thread, neither codec uses any of this.

Speed compared with one thread, for the mean time of the frames, on performance cores of an Intel Core Ultra 9 285HX. The contents are those of the next section. The encoder has the settings of the presets for each speed:

| | 2 threads | 4 threads | 8 threads |
| --- | --- | --- | --- |
| Encoder, recording, speed 4 | 1.18 | 1.54 | 1.66 |
| Encoder, recording, speed 8 | 1.27 | 1.83 | 2.09 |
| Encoder, synthetic desktop, speed 8 | 1.32 | 1.79 | 1.92 |
| Encoder, film with noise, speed 4 | 1.56 | 2.47 | 3.07 |
| Encoder, film with noise, speed 8 | 1.39 | 1.68 | 1.72 |
| Encoder, whole screen changes, speed 8 | 1.33 | 1.40 | 1.40 |
| Decoder, recording | 1.23 | 1.80 | 2.00 |
| Decoder, synthetic desktop | 1.28 | 1.53 | 1.58 |
| Decoder, film with noise, 2 Mbit/s | 1.57 | 2.53 | 2.39 |
| Decoder, film with noise, 10 Mbit/s | 1.58 | 1.56 | 1.34 |
| Decoder, whole screen changes, 10 Mbit/s | 1.46 | 1.39 | 1.22 |

So more than 4 threads help little at these sizes. For pictures of 1920 × 1080 pixels, the encoder uses 17.5 MB with one thread, 19.2 MB with 2, 20.2 MB with 4 and 22.1 MB with 8. The decoder uses 14.5, 15.3, 15.8 and 16.6 MB. The stacks of the threads are not included.

## Speed

The code uses `wide` for the vector instructions, `safe_arch` or `core::arch::wasm32` for the few that `wide` does not have. It has no `unsafe`. The baseline is SSE2 on x86-64, whereas libvpx selects AVX2 when it runs.

These are the times relative to the libvpx of `xmf.dll`, with `codegen-units = 1`: for the median frame, for the 95th percentile, and for all frames together. The encoder and libvpx encode the same frames in turn, and the shortest time of 3 or 4 rounds counts for each frame. The median and the percentile do not include the frames that the rate control drops, which take almost no time. Each number is the highest of 3 such runs. Two runs differ by up to 5%. The process has one thread, except in the last table. It only runs on one core of an Intel Core Ultra 9 285HX, with a high priority. This processor has two kinds of cores, and the performance ones are the reference. The recording is a real one of 1920 × 1200 pixels. The synthetic desktop has 1920 × 1080 pixels, with more changes per frame than usual: text everywhere, scrolling and new windows.

On a performance core:

| | Recording | Synthetic desktop |
| --- | --- | --- |
| Decoder | 0.80, 0.88, 0.82 | 0.81, 0.75, 0.79 |
| Encoder, speed 4, settings of the preset default | 0.59, 0.73, 0.62 | 0.82, 0.87, 0.83 |
| Encoder, speed 8, settings of the preset sane | 0.64, 0.68, 0.65 | 0.77, 0.88, 0.76 |
| Encoder, speed 12, settings of the preset best performance | 0.59, 0.76, 0.62 | 0.67, 0.81, 0.68 |

Two contents for which almost every macroblock changes, with the settings of the same presets:

| | Film with noise | Whole screen changes at each frame |
| --- | --- | --- |
| Decoder, 2 Mbit/s | 1.06, 1.03, 1.05 | |
| Decoder, 10 Mbit/s | 0.96, 0.75, 0.92 | 0.80, 0.72, 0.80 |
| Encoder, speed 4 | 0.97, 0.96, 0.94 | 0.84, 0.84, 0.84 |
| Encoder, speed 8 | 0.98, 0.99, 0.94 | 0.82, 0.75, 0.78 |
| Encoder, speed 12 | 0.95, 0.95, 0.90 | 0.76, 0.75, 0.74 |

On an efficiency core:

| | Recording | Synthetic desktop |
| --- | --- | --- |
| Decoder | 0.93, 1.01, 0.94 | 0.87, 0.80, 0.83 |
| Encoder, speed 4, settings of the preset default | 0.64, 0.76, 0.66 | 0.82, 0.88, 0.82 |
| Encoder, speed 8, settings of the preset sane | 0.70, 0.78, 0.72 | 0.78, 0.87, 0.79 |
| Encoder, speed 12, settings of the preset best performance | 0.69, 0.79, 0.69 | 0.73, 0.82, 0.74 |

| | Film with noise | Whole screen changes at each frame |
| --- | --- | --- |
| Decoder, 2 Mbit/s | 1.17, 1.14, 1.18 | |
| Decoder, 10 Mbit/s | 1.01, 0.81, 0.98 | 0.87, 0.79, 0.86 |
| Encoder, speed 4 | 0.99, 1.00, 0.96 | 0.87, 0.88, 0.86 |
| Encoder, speed 8 | 1.01, 1.01, 0.98 | 0.85, 0.78, 0.82 |
| Encoder, speed 12 | 0.99, 1.00, 0.96 | 0.79, 0.78, 0.77 |

The decoder is thus slower than libvpx on the film at 2 Mbit/s. All the other contents take about the same time or less.

With several threads, on the performance cores. libvpx still has one thread, since `xmf.dll` ignores their number for VP8:

| | 2 threads | 4 threads | 8 threads |
| --- | --- | --- | --- |
| Decoder, recording | 0.76, 0.58, 0.70 | 0.40, 0.40, 0.41 | 0.39, 0.51, 0.43 |
| Decoder, synthetic desktop | 0.69, 0.60, 0.64 | 0.43, 0.63, 0.50 | 0.42, 0.66, 0.55 |
| Decoder, film with noise, 2 Mbit/s | 0.67, 0.67, 0.68 | 0.39, 0.39, 0.41 | 0.40, 0.41, 0.39 |
| Decoder, film with noise, 10 Mbit/s | 0.55, 0.65, 0.58 | 0.54, 0.65, 0.58 | 0.56, 0.75, 0.61 |
| Decoder, whole screen changes, 10 Mbit/s | 0.55, 0.58, 0.56 | 0.53, 0.61, 0.55 | 0.69, 0.71, 0.69 |
| Encoder, recording, speed 4 | 0.50, 0.48, 0.50 | 0.38, 0.38, 0.37 | 0.38, 0.33, 0.35 |
| Encoder, recording, speed 8 | 0.51, 0.51, 0.51 | 0.32, 0.32, 0.33 | 0.29, 0.34, 0.31 |
| Encoder, synthetic desktop, speed 8 | 0.58, 0.66, 0.58 | 0.39, 0.55, 0.41 | 0.37, 0.56, 0.40 |
| Encoder, film with noise, speed 4 | 0.60, 0.62, 0.60 | 0.36, 0.41, 0.38 | 0.30, 0.39, 0.33 |
| Encoder, film with noise, speed 8 | 0.74, 0.76, 0.68 | 0.59, 0.59, 0.54 | 0.59, 0.61, 0.55 |
| Encoder, whole screen changes, speed 8 | 0.60, 0.60, 0.59 | 0.56, 0.46, 0.54 | 0.60, 0.44, 0.57 |

With the noise, the time goes to the variance at fractions of a pixel, the six-tap filter, the transform, the sums of absolute differences and the coefficients to write. libvpx has AVX2 or SSSE3 code for all but the last.

With an automatic speed, which can hide a part of the difference, the median and the 95th percentile on the recording are 0.58 and 0.72 for `XmfVpxEncoder` with the preset default, 0.62 and 0.75 with sane, 0.70 and 0.77 with best performance, and 0.56 and 0.73 for `XmfRecorder` with 24 frames per second and quality 5. This is one run on a performance core.

What made the most difference, compared with a direct port:

- Rows are read at computed positions. `chunks` divides by the stride each time.
- Rows of 8 samples go to vector registers as integers. A copy to an array of rows, read again as vectors, makes the processor wait. For the same reason, the filters of the edges are always inline.
- The vertical edges of a macroblock are filtered together, between two transpositions of the whole macroblock. One edge after the other reads samples of which a part was just written, and the processor waits.
- The coefficients are first expanded to a list of booleans with their probabilities, which the arithmetic encoder writes without a branch. The processor cannot predict them. For the same reason, the number of coefficients of a block comes from a table, and the decoder applies a sign without a branch. `NearMvs::find` only has one, for neighbors that did not move. It is easy to predict, because they are together in the picture.
- The arithmetic encoder waits for each new range to compute the next one. A boolean and its probability are thus kept as a single factor, so that one product and one table give the next range. The symbols are counted once for the whole frame.
- The encoder reads the picture of the caller in place, without a copy of the frame. The prediction of the mode `Dc`, which almost every macroblock tries, is compared as a value and not written to a block.
- The variance keeps the rows of the horizontal average in memory before the vertical one. With only the last row in a register, the compiler replaces the averages of bytes by longer code with 16-bit values.
- The loop filter alternates between edges that do not depend on each other: luma and chroma, two rows of macroblocks, or the levels to compare. Otherwise, the processor mostly waits for the edge before.
- The search for the level of the loop filter copies, filters and compares one row of macroblocks at a time, for up to three levels at once, in small buffers that stay in the cache. A frame does not fit in it.
- The same search first finds the lowest level that can change each edge between two macroblocks, once per frame. Below it, there is nothing to filter, and the error is the one without the filter, which is also computed once. An edge is checked again when a level changed the samples around it. The errors are thus the same as with all edges, and so is the level. This does not help with noise, where almost all levels change all edges, so the search skips the check for the rows after one where it was useless.
- The motion search reuses what it already computed, and stops the sums of absolute differences that are too large. It compares the macroblock with those of its neighbors only when the result matters.
- The encoder does not transform the blocks whose differences are so small that all coefficients would be zero. `max_empty_sad` in `quantizer.rs` explains the limits. When the macroblock is the same as its prediction, nothing is computed at all.
- The encoder does not compare a prediction whose mode alone costs more than the best one so far.
- The residual is added to two blocks at once, which takes as long as one.
- The predictions of the chroma modes are compared in registers, without writing them to a block.
- The sums of the neighbors, for the mode `Dc`, add 8 samples in one 64-bit integer.
- The decoder keeps the same buffer for the coefficients of all macroblocks. It clears each block right after it used it, when it is still in the cache.
- The arithmetic decoder also waits for each new range. Two tables give the shift and the next range, and its fields stay in registers when the data ends.
- Each 4x4 block of an intra macroblock needs the samples of the one before. The decoder keeps them in registers, and predicts a block with averages of bytes in one 128-bit integer. Otherwise, it reads samples that were just written, and the processor waits. The mode `TrueMotion` uses vector registers for the same reason: the compiler does not always inline `map` on arrays, and a call goes through the memory. The encoder tries all modes for each block of a key frame, which then takes 20 to 30% longer.

## Tests

`cargo test` uses the streams of `tests/data`, and streams that `tests/decoding/craft.rs` makes. `tests/encoding/sequence.rs` makes the pictures to encode. The checksums come from `xmf.dll` for the decoder, and from libvpx 1.10.0 built from its C code for the encoder, with a clock that the tests control. `src/encoder/known_answers.rs` has checksums of the functions of libvpx, with vector code where XMF uses it. The vector code of the loop filter and of the six-tap filter is compared with simple scalar versions.

The tests that compare both codecs with an `xmf.dll` on more streams, valid and damaged, are ignored by default. The DLL must use libvpx 1.10.0. To run them:

```powershell
$env:XMF_REFERENCE_LIBRARY = "path of xmf.dll"; cargo test --release -p xmf-vp8 -- --include-ignored
```

They compare the encoders with the three presets, also on patterns of 0 and 255 with coarse quantizers and reference flags, and with extreme bitrates.
