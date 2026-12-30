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

## Left out

- Spatial and temporal layers, simulcast, the NAL units of scalable streams, slices with a limited size.
- The balance of the work between threads, which depends on the clock, so that the packets are always the same.
- Long term references for the camera. They only help when the other side reports losses.
- Reports of losses, denoising, scaling, changes of the settings of an encoder, statistics, traces, and other numbers for the parameter sets.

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

A packet is a whole access unit. openh264 also takes the NAL units one by one.

## What is supported

Progressive streams of 4:2:0 with 8 bits per sample: I, P and B slices, CAVLC and CABAC, samples without coding (`I_PCM`), transforms of 8x8, scaling lists, explicit and implicit weights, spatial and temporal direct prediction, several slices, slice groups and slices in any order, up to 16 references with reordering, marking commands and long-term references, skipped frame numbers, and cropping. Redundant slices are ignored.

48 of the 55 streams of the folder `res` of openh264 give the same samples as openh264, in the same order. The others are the 6 streams with temporal direct prediction and the one without a base layer, see below. The test `streams_decode_like_the_reference` checks this.

`src/decoder/random` makes random streams with what these files do not have. FFmpeg 9.1 gives the same frames for those with a single slice per picture and without slice groups, which it does not support. For the slice group maps that the files do not use, the only check is that the decoder finds the maps of the test.

## Differences

Two differences are about temporal direct prediction. The decoder follows the specification there, and FFmpeg does the same. The 6 streams `VID_*_temporal_direct.264` depend on them, and have their own MD5s in the tests:

- In a skipped macroblock of a B slice, the blocks of 8x8 can have different motion. The deblocking filter then smooths the edges between them. openh264 does not filter the inside of skipped macroblocks.
- With CAVLC, when some of the 8x8 blocks of a macroblock use direct prediction, the vectors of the others are predicted from them too, with their reference. openh264 counts them as blocks without a reference, except with CABAC.

The others, where what is said about openh264 comes from its source:

- There is no error concealment. After a damaged picture, the decoder returns `KeyFrameRequired` until the next IDR picture. Pictures without all their macroblocks are errors.
- Frames are always in output order. The number of frames that wait comes from the stream (`max_num_reorder_frames`), or from its level if it does not say. openh264 guesses when a frame is ready, so it can show frames earlier. As in openh264, there is no delay for the baseline profile.
- openh264 only accepts the slice group maps of types 0 and 1. This decoder accepts the 7 types.
- When the stream skips frame numbers and says that it can, the skipped frames take places among the references, as the specification says. openh264 does not add them.
- When both lists of a B slice are the same and have several pictures, the first two of the second list are swapped, as the specification says. openh264 does not swap them.
- An entry of a reference list without a picture is an error only if a block uses it. openh264 repeats the entry before it.
- openh264 only calculates the picture order count for streams of its type 0. This decoder does it for the three types.
- Monochrome streams give `Unsupported`.

## Left out

- The layers of scalable and multiview streams (SVC and MVC): NAL units of types 14, 15 and 20 are ignored. `sps_subsetsps_bothVUI.264` only has such a layer, so it gives no frame, where openh264 gives one.
- Interlaced streams, data partitions, switching slices, lossless macroblocks, other chroma formats and more than 8 bits per sample: `Unsupported`.
- `DecodeParser`, the statistics and the other options.
- Threads.

## Damaged streams

Everything that a stream says is checked, and the loops end with the data. A packet can only have a few pictures, and sizes are limited by `max_frame_pixels`, so the memory is limited too. The tests decode packets cut at every length, damaged streams and random bytes.
