# Porting notes

This crate replaces openh264 v2.7.0 for XMF. No other H.264 implementation was used.

# Encoder

`src/encoder` is a translation of the encoder of openh264, from its C++ code without assembly. For the same settings, it writes the same packets, byte for byte. The tests of `tests/encoding/reference.rs` check this, and those of `conformance.rs` check the MD5 of some of these packets without openh264. `src/encoder/round_trip.rs` checks that the decoder gives the pictures that the encoder keeps.

## API

| openh264 | Here |
| --- | --- |
| `WelsCreateSVCEncoder`, `ISVCEncoder::InitializeExt` | `Encoder::new(EncoderConfig)` |
| `EncodeFrame`, `SSourcePicture`, `SFrameBSInfo` | `Encoder::encode`, `Image`, `Packet`. A packet is a whole access unit with start codes, and with the parameter sets before a key frame |
| `videoFrameTypeSkip` | `None` |
| `ForceIntraFrame` | `FrameFlags::force_key_frame` |
| `SEncParamExt` | `EncoderConfig` |
| `iUsageType` | `Content` |
| `iRCMode` | `RateControl`. The mode with a buffer is left out |
| `iComplexityMode` | `Complexity` |
| `bEnableLongTermReference` | `EncoderConfig::long_term_references`, for the screen |
| `sVideoSignalType` | `EncoderConfig::color` |
| `iMultipleThreadIdc`, `uiSliceNum` | `EncoderConfig::threads`, `EncoderConfig::slices` |
| `Uninitialize`, `WelsDestroySVCEncoder` | `Drop` |

## Behavior kept from openh264

- I and P frames, one reference for each frame, and one motion vector for each 8x8 block at the smallest. There are no B frames and no 8x8 transforms, even in the High profile.
- An odd width or height loses its last column or row.
- Adaptive quantization is never used, and the background detection is only for the camera.
- With several threads and several slices, the edges between the slices are not filtered.
- When a picture is compared with a scene reference that is not its best reference, the comparison uses the decoded picture. Everywhere else with long term references, it uses the source.
- The cost that the search by sums saves is added up since the start of the stream.
- A forced key frame starts a new window for the limit of the bitrate.

## Differences

- There is no limit on the size of a packet, except for the few codes that a level does not allow (`EncodeError::TooLarge`). openh264 has a fixed buffer. So very large frames, such as noise with a low quantizer, are always coded with the quantizer that was chosen.
- After an error, the next frame is a key frame.
- `EncoderConfig::repeat_edges` completes the last macroblocks with the last column and row of the picture. openh264 always uses black, which changes the colors at the edges when a size is not a multiple of 16, as with 1080 rows. The packets are those of openh264 without this option, which is the default.

## Left out

These are left out of `Encoder`. Some of them are in `DesktopEncoder`, see below.

- Spatial and temporal layers, simulcast, the NAL units of scalable streams, slices with a limited size.
- The balance of the work between threads, which depends on the clock, so that the packets are always the same.
- Long term references for the camera. They only help when the other side reports losses.
- Reports of losses, denoising, scaling, changes of the settings of an encoder, statistics, traces, and other numbers for the parameter sets.

# Encoder for remote desktops

`src/encoder/desktop` is not in openh264. `DesktopEncoder` uses the transforms, the predictions and the entropy coding above, but makes its own choices, for a screen that someone looks at while it changes:

- **What changed.** The macroblocks are compared with the previous image, or only those in `FrameOptions::changed`. The others are skipped, and nothing else is done for them, not even a copy: the encoder has two pictures, and only updates in each one what the last two frames changed. So the time of a frame depends on what changed, not on the size of the screen.
- **What moved.** The caller can tell it with `FrameOptions::moved`, and each move is checked. Otherwise the encoder looks for samples of the macroblocks that changed in the previous image, in all directions, and then finds whole areas. A hint that is wrong only costs bits.
- **What is somewhere else.** When a part of the screen is new, a table has the hash of each of its blocks of 8x8. They are compared with the blocks at all the positions of the previous image. Text finds its letters like this.
- **The rate.** Each frame has a target and a limit, from what the connection still has to carry. The quantizer follows the target inside the frame. What does not fit under the limit stays for the next frames, instead of making this one late. If nothing changes, the next frames make the picture better, up to `min_quantizer`. With a bitrate of 0, everything that changes has this quality at once.
- **The filter.** The deblocking filter takes samples from both sides of an edge. So a rough macroblock also blurs those next to it, even if they did not change. The encoder counts this as a lower quality, and repairs them as soon as there are bits for it.
- **Two views.** For 4:4:4 colors in two pictures of 4:2:0, each view has its own reference, as a long-term reference, and its own state. Only the rate is shared. New content is hard to recognize in the second picture, since colors differ less than the luma. So `DesktopPacket::new_content` of the main picture tells where it is, and `FrameOptions::new_content` uses it for the other one: these macroblocks are not searched at the same place.
- **Starting without a key frame.** With `FrameOptions::refresh`, the picture is coded again without references, a few rows in each frame. The rows that are done do not use those that are not. A recovery point message tells it to the decoder.
- **Threads.** A frame has one slice for each thread, with about the same work. The filter does not cross the slices then.

The settings can change between frames, without a key frame.

# Decoder

The decoder comes from openh264 v2.7.0. It keeps the behavior of openh264 for valid streams, but not its structure: the parts follow the specification (ITU-T H.264), and `src/decoder/mod.rs` lists them.

## API of the decoder

| openh264 | Here |
| --- | --- |
| `WelsCreateDecoder`, `ISVCDecoder::Initialize` | `Decoder::new(DecoderConfig)` |
| `DecodeFrameNoDelay`, `DecodeFrame2` | `Decoder::decode`, then `Decoder::next_frame` until it returns `None` |
| `DECODER_OPTION_END_OF_STREAM`, `FlushFrame` | `Decoder::flush`, then `Decoder::next_frame` |
| `SBufferInfo`, `SSysMEMBuffer` and the pointers to the planes | `Frame`, which shares the memory of the decoder and stays valid as long as it exists |
| `DECODING_STATE` | `DecodeError` |
| `Uninitialize`, `WelsDestroyDecoder` | `Drop` |
| Nothing | `Frame::color`: the colors that the stream announces |
| Nothing | `Decoder::configure`, for the `avcC` box of MP4 files. The packets then have sizes instead of start codes |
| Nothing | `access_units`, which splits a file with start codes into packets |
| Nothing | `DecoderConfig::max_frame_pixels`. Its default value is the limit of level 6.2 |
| Nothing | `DecoderConfig::any_format`, then `Frame::chroma_format`, `Frame::bit_depths` and `Frame::deep_planes` |

A packet is a whole access unit. openh264 also takes the NAL units one by one.

## What is supported

Progressive streams of 4:2:0 with 8 bits per sample: I, P and B slices, CAVLC and CABAC, samples without coding (`I_PCM`), transforms of 8x8, scaling lists, explicit and implicit weights, spatial and temporal direct prediction, several slices, slice groups and slices in any order, up to 16 references with reordering, marking commands and long-term references, skipped frame numbers, and cropping. Redundant slices are ignored.

Lossless macroblocks work too.

With the feature `chroma-formats`, streams of 4:0:0 give frames of 4:2:0 with gray in the chroma planes. With `DecoderConfig::any_format`, the decoder then also accepts 4:2:2, 4:4:4 and 9 to 14 bits per sample, also with other depths for the luma and the chroma. Without it, they give `Unsupported`, because a caller that expects 4:2:0 would read the planes wrongly. More than 8 bits need the feature `deep-color`, which includes the other one.

Both are off by default, because they make programs larger: a WebAssembly module with the decoder has 157 KB (compressed), 203 KB with `chroma-formats` and 256 KB with `deep-color`. The code of 4:2:0 with 8 bits is separate from the one of all the formats, so that the compiler knows the format. With the same code for both, decoding took 4 to 8% longer. Samples of more than 8 bits have simple functions, without vectors. The tests compare them with the fast ones of 8 bits.

These formats were compared with FFmpeg 9.1: 400 random streams with the same depth for the luma and the chroma, which is all that FFmpeg supports, and 144 streams of x264 in 4:0:0, 4:2:0, 4:2:2 and 4:4:4 with 8 and 10 bits, 48 of them lossless. For streams of 4:0:0, FFmpeg sometimes gives chroma planes that are not gray. Here they always are. Old versions of x264 (before build 151) wrote streams of 4:4:4 with CABAC and 8x8 transforms in another way than the specification, and these are not decoded rightly.

A sequence can allow interlaced pictures, as those of some cameras do, if all its pictures are frames. Streams of the encoders of Intel, Media Foundation and x264 were compared with FFmpeg 9.1, with and without B-frames, intra refresh and several slices.

A stream can start with a key frame, or with a recovery point message. In the second case, the first frames are not given: they come once the pictures are right.

48 of the 55 streams of the folder `res` of openh264 give the same samples as openh264, in the same order. The others are the 6 streams with temporal direct prediction and the one without a base layer, see below. The test `streams_decode_like_the_reference` checks this.

`src/decoder/random` makes random streams with what these files do not have. FFmpeg 9.1 gives the same frames for those with a single slice per picture and without slice groups, which it does not support. For the slice group maps that the files do not use, the only check is that the decoder finds the maps of the test.

## Differences

Two differences are about temporal direct prediction. The decoder follows the specification there, and FFmpeg does the same. The 6 streams `VID_*_temporal_direct.264` depend on them, and have their own MD5s in the tests:

- In a skipped macroblock of a B slice, the blocks of 8x8 can have different motion. The deblocking filter then smooths the edges between them. openh264 does not filter the inside of skipped macroblocks.
- With CAVLC, when some of the 8x8 blocks of a macroblock use direct prediction, the vectors of the others are predicted from them too, with their reference. openh264 counts them as blocks without a reference, except with CABAC.

The others, where what is said about openh264 comes from its source:

- There is no error concealment. After a damaged picture, the decoder returns `KeyFrameRequired` until the next IDR picture. Pictures without all their macroblocks are errors.
- Frames are always in output order. The number of frames that wait comes from the stream (`max_num_reorder_frames`), or from its level if it does not say. openh264 guesses when a frame is ready, so it can show frames earlier. As in openh264, there is no delay for the baseline profile.
- With `DecoderConfig::low_delay`, each frame is ready as soon as its packet is decoded, for remote desktops. The frames then come in decoding order, and `Frame::is_late` tells which ones should have been shown before another one that was already given. It is false for all the frames of a stream that does not reorder them.
- openh264 only accepts the slice group maps of types 0 and 1. This decoder accepts the 7 types.
- When the stream skips frame numbers and says that it can, the skipped frames take places among the references, as the specification says. openh264 does not add them.
- When both lists of a B slice are the same and have several pictures, the first two of the second list are swapped, as the specification says. openh264 does not swap them.
- An entry of a reference list without a picture is an error only if a block uses it. openh264 repeats the entry before it.
- openh264 only calculates the picture order count for streams of its type 0. This decoder does it for the three types.
- openh264 only accepts 4:2:0 with 8 bits. See above for the other formats.

## Left out

- The layers of scalable and multiview streams (SVC and MVC): NAL units of types 14, 15 and 20 are ignored. `sps_subsetsps_bothVUI.264` only has such a layer, so it gives no frame, where openh264 gives one.
- Interlaced pictures, data partitions, switching slices, and color planes in separate slices: `Unsupported`.
- `DecodeParser`, the statistics and the other options.
- Threads.

## Damaged streams

Everything that a stream says is checked, and the loops end with the data. A packet can only have a few pictures, and sizes are limited by `max_frame_pixels`, so the memory is limited too. The tests decode packets cut at every length, damaged streams and random bytes.

# Speed

One thread. This crate has no `unsafe`: `wide` has most of the SSE2 instructions, and `safe_arch` the few others. On processors with AVX2, the crate `xmf-vp9-avx2` has the vectors of 32 bytes, for the interpolation, and in the encoder also for the Hadamard transforms, the transform with the quantization, and the search along lines. The processor is checked when it runs, as openh264 does. The feature `avx2`, on by default, can be turned off. The packets and the pictures are the same, byte for byte, with and without AVX2.

These are the times relative to openh264 v2.7.0 with its assembly: for the median frame, for the 95th percentile, and for all frames together. openh264 is built with nasm 2.16.03 and clang-cl 23.1.7 (`-O2`, `HAVE_AVX2`), and this crate with Rust 1.89 and `codegen-units = 1`. Both work on the same frames in turn, and the shortest time of several rounds counts for each frame. Each number is the highest of at least 3 such runs. The first version of this crate was only measured once. The column SSE2 is this crate without the feature `avx2`, while openh264 still uses AVX2. The process only runs on one performance core of an Intel Core Ultra 9 285HX. The AVX2 code of openh264 can leave the processor in a state that slows down the SSE2 code that comes next, so this state is reset before each measure of this crate.

The recording is a real one of 1920 × 1200 pixels. The synthetic desktop has 1920 × 1080 pixels, and the synthetic film 1280 × 720.

| Encoder | First version | SSE2 | AVX2 |
| --- | --- | --- | --- |
| Recording, low complexity | 1.75, 2.66, 2.02 | 0.73, 0.63, 0.67 | 0.72, 0.60, 0.65 |
| Recording, low complexity, CABAC | 1.76, 2.45, 2.00 | 0.78, 0.66, 0.70 | 0.76, 0.61, 0.66 |
| Desktop, low complexity | 1.73, 1.73, 1.72 | 0.77, 0.90, 0.85 | 0.74, 0.86, 0.82 |
| Desktop, high complexity, CABAC | 1.95, 1.62, 1.97 | 1.10, 0.89, 1.05 | 0.98, 0.91, 0.98 |
| First key frame of the desktop, low complexity | 1.61 | 0.82 | 0.79 |
| Film, low complexity | 2.24, 0.96, 2.05 | 1.30, 0.68, 1.21 | 1.06, 0.68, 0.98 |
| Film, medium complexity | 2.25, 1.54, 2.19 | 1.34, 0.77, 1.27 | 1.11, 0.75, 1.02 |
| Film, high complexity, CABAC, 8 Mbit/s | 1.97, 1.44, 1.93 | 1.32, 0.88, 1.28 | 1.06, 0.78, 1.03 |

| Decoder | First version | SSE2 | AVX2 |
| --- | --- | --- | --- |
| Recording | 1.31, 1.03, 1.16 | 0.92, 0.92, 0.87 | 0.97, 0.98, 0.92 |
| Recording, CABAC | 1.03, 0.74, 0.95 | 0.79, 0.71, 0.76 | 0.81, 0.73, 0.79 |
| Desktop | 1.34, 1.07, 1.19 | 0.93, 1.04, 0.92 | 0.95, 1.29, 0.98 |
| Film | 1.55, 0.74, 1.38 | 1.12, 0.63, 1.01 | 1.04, 1.03, 1.00 |
| Film, CABAC, 8 Mbit/s | 0.93, 0.65, 0.90 | 0.76, 0.60, 0.75 | 0.75, 0.75, 0.75 |

The last column of the decoder is newer than the others: it was measured with 60 frames of each content instead of 20, and after the other formats came. The start of the film, where this decoder is faster, counts less then.

With AVX2, all contents take less time in total than with openh264, except the film: 2 to 3% more to encode with medium and high complexity, and up to 3% more to decode, if it has 100 frames or more. The median frame of the film takes 6 to 11% more to encode.

## Encoder for remote desktops

These are times in milliseconds for each frame after the first one: the median, the 95th percentile and the longest. openh264 is in its mode for screens, with the same bitrate, one slice for each thread, and a low complexity. The contents are synthetic. The last two columns have openh264 first, then this encoder without hints. The quality is higher here because the encoder uses what is left of the bitrate to make a still picture better.

1920 × 1088, 10 Mbit/s, one thread:

| Content | openh264 | Here | With hints | Bytes per frame | PSNR of the luma |
| --- | --- | --- | --- | --- | --- |
| Typing | 9.4, 9.6, 11.2 | 0.47, 0.69, 1.0 | 0.09, 0.14, 0.75 | 97, 183 | 45.5, 48.8 |
| Scrolling | 11.5, 12.8, 13.0 | 6.3, 9.2, 9.5 | 7.8, 8.5, 8.6 | 5201, 7774 | 46.3, 49.1 |
| Moving window | 17.0, 17.9, 25.6 | 2.0, 3.1, 7.4 | 1.4, 1.8, 2.4 | 2215, 2800 | 44.6, 47.9 |
| Video in a part | 15.4, 15.6, 33.8 | 3.0, 3.1, 6.7 | 2.7, 2.8, 9.4 | 1885, 3648 | 43.9, 46.9 |
| New screens | 48.9, 53.2, 53.2 | 16.6, 17.3, 17.4 | 17.5, 18.2, 18.3 | 39925, 36546 | 41.7, 49.6 |

1920 × 1088, 10 Mbit/s, four threads:

| Content | openh264 | Here | With hints | Bytes per frame | PSNR of the luma |
| --- | --- | --- | --- | --- | --- |
| Typing | 8.9, 9.2, 9.8 | 0.28, 0.34, 0.77 | 0.09, 0.14, 0.76 | 147, 183 | 45.5, 48.9 |
| Scrolling | 10.2, 11.2, 11.7 | 3.6, 4.4, 4.4 | 3.2, 3.8, 4.0 | 5359, 7859 | 46.3, 49.2 |
| Moving window | 9.4, 12.4, 16.9 | 1.1, 1.4, 2.4 | 0.67, 0.91, 1.1 | 3200, 2906 | 44.8, 48.1 |
| Video in a part | 8.7, 9.2, 17.2 | 1.2, 1.3, 3.8 | 1.1, 1.2, 3.8 | 2246, 3802 | 44.1, 46.9 |
| New screens | 16.4, 22.5, 22.7 | 5.5, 6.9, 7.0 | 5.5, 7.1, 7.3 | 39625, 36643 | 42.0, 49.6 |

3840 × 2160, 20 Mbit/s, one thread:

| Content | openh264 | Here | With hints | Bytes per frame | PSNR of the luma |
| --- | --- | --- | --- | --- | --- |
| Typing | 41.5, 49.2, 49.2 | 1.9, 4.6, 4.6 | 0.31, 3.2, 3.2 | 1016, 149 | 45.8, 51.2 |
| Scrolling | 63.0, 76.5, 76.5 | 10.1, 35.3, 35.3 | 8.3, 10.2, 10.2 | 8118, 15168 | 46.4, 53.2 |
| Moving window | 74.7, 104, 104 | 6.3, 10.7, 10.7 | 3.9, 8.2, 8.2 | 8989, 5230 | 45.0, 50.5 |
| Video in a part | 62.8, 135, 135 | 12.1, 42.8, 42.8 | 10.1, 39.3, 39.3 | 9676, 16163 | 44.2, 48.2 |
| New screens | 148, 158, 158 | 51.2, 57.3, 57.3 | 53.6, 56.9, 56.9 | 77460, 71786 | 42.9, 52.9 |

3840 × 2160, 20 Mbit/s, four threads:

| Content | openh264 | Here | With hints | Bytes per frame | PSNR of the luma |
| --- | --- | --- | --- | --- | --- |
| Typing | 39.6, 45.9, 45.9 | 1.0, 3.0, 3.0 | 0.34, 3.1, 3.1 | 1826, 165 | 46.6, 51.1 |
| Scrolling | 43.6, 49.3, 49.3 | 4.7, 16.2, 16.2 | 4.0, 4.8, 4.8 | 8916, 15255 | 47.5, 53.1 |
| Moving window | 53.4, 66.6, 66.6 | 2.5, 3.9, 3.9 | 2.0, 4.0, 4.0 | 10443, 5328 | 46.0, 50.3 |
| Video in a part | 43.2, 89.9, 89.9 | 4.2, 16.7, 16.7 | 3.4, 15.0, 15.0 | 11165, 16445 | 44.8, 48.2 |
| New screens | 80.3, 102, 102 | 19.2, 21.6, 21.6 | 18.1, 20.6, 20.6 | 76065, 73581 | 43.0, 52.8 |

The next table has new screens of a real recording, with text, where every frame is another screen. The quantizer is fixed: 26 for openh264, and 24 here, which gives a better quality with about the same size. 4:4:4 is two views for each screen, and openh264 then has an encoder for each view. Its time for both is the sum of the two medians.

| Content | openh264 | Here | Bytes per screen | PSNR of the luma |
| --- | --- | --- | --- | --- |
| 1920 × 1088, 4:2:0, one thread | 30.1, 38.7, 48.3 | 13.4, 18.9, 19.4 | 69862, 67742 | 43.2, 44.6 |
| 1920 × 1088, 4:4:4, one thread | 47.2 | 25.2, 43.2, 45.5 | 99111, 100357 | 43.2 and 48.3, 44.6 and 49.7 |
| 1920 × 1088, 4:2:0, four threads | 19.0, 24.8, 26.8 | 7.1, 9.7, 9.8 | 73500, 68221 | 43.2, 44.6 |
| 1920 × 1088, 4:4:4, four threads | | 14.0, 20.6, 20.8 | 101112 | 44.6 and 49.7 |
| 3840 × 2176, 4:2:0, four threads | 93.8, 122, 122 | 35.6, 56.4, 56.4 | 353123, 334793 | 43.0, 44.5 |

**The longest frame.** A key frame costs about as much as a new screen, and its size has the limit of the other frames. With `FrameOptions::refresh`, the whole picture is new after 30 frames, and no frame takes long. These are the longest frames of a stream after its first one, with four threads, for typing and for a video in a part of the screen:

| Size | Key frame | Refresh in 30 frames | Refresh in 10 frames |
| --- | --- | --- | --- |
| 1920 × 1088 | 5.0, 4.5 | 0.75, 3.5 | 0.81, 3.0 |
| 3840 × 2160 | 11.6, 15.2 | 2.9, 13.4 | 2.9, 10.4 |

A new screen is the worst case. With four threads and real screens, the longest one took 9.8 ms at 1920 × 1088, and 56 ms at 3840 × 2176, where the median is 30 to 36 ms.

## WebAssembly

With `simd128`, `wide` uses most of the vectors. `src/common/simd128.rs` has the few instructions that `wide` 0.7.33 does lane by lane or does not have. They make the encoder up to twice as fast when much changes, and the decoder 1.1 to 1.5 times as fast. Without `simd128`, the decoder takes 4 to 5 times as long for video, so a page should have it. All the builds give the same packets and the same frames.

Rust 1.100.0 and 1.100.1 make wrong code of some loops with `simd128`: one in the tests of this crate, and none that was found in the codec. Rust 1.97.1 does not.

These are times in milliseconds in Node 22 for frames of 1920 × 1088, with one thread, as above: the median and the longest.

| Content | Encoder before | Encoder | With hints | Decoder before | Decoder |
| --- | --- | --- | --- | --- | --- |
| Typing | 0.51, 1.2 | 0.53, 1.2 | 0.13, 0.72 | 1.3, 1.6 | 1.2, 1.7 |
| Scrolling | 5.0, 13.3 | 4.1, 9.8 | 3.7, 8.8 | 1.8, 2.9 | 1.6, 2.6 |
| Moving window | 2.1, 3.3 | 1.8, 2.7 | 1.6, 2.6 | 1.4, 1.7 | 1.2, 1.6 |
| Video in a part | 6.9, 10.7 | 3.2, 8.3 | 2.9, 8.1 | 2.3, 4.3 | 1.8, 3.4 |
| New screens | 27.2, 30.3 | 18.4, 22.3 | 16.6, 20.2 | 5.3, 8.0 | 4.6, 5.3 |
| New screens, real | 29.9, 46.8 | 19.4, 30.3 |  | 8.0, 14.6 | 6.7, 12.7 |
