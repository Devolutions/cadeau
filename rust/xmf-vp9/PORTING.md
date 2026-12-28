# Porting notes

How this crate replaces libvpx 1.10.0 behind `XmfVpxDecoder` and `XmfVpxImage`. It decodes VP9 only.

## API

| C | Rust |
| --- | --- |
| `XmfVpxDecoder_Create` | `Decoder::new`. It cannot fail. The `w` and `h` of the configuration are not needed: libvpx ignores them for VP9. |
| `XmfVpxDecoder_Decode` | `Decoder::decode` |
| `XmfVpxDecoder_GetNextFrame` | `Decoder::next_frame`. `None` is `NO_FRAME_AVAILABLE`. |
| `XmfVpxDecoder_Destroy` | `Drop` |
| `XmfVpxImage_GetWidth`, `GetHeight` | `Frame::width`, `Frame::height` |
| `XmfVpxImage_GetPlane`, `GetStride` | `Plane::data`, `Plane::stride`, in bytes. The rows have no padding or alignment. |
| `XmfVpxImage_GetColorSpace`, `GetColorRange` | `Frame::color_space() as i32`, `Frame::color_range() as i32` |

A `Frame` is valid until the next call to `decode`, as with libvpx. Clone it to keep it longer.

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

## Tests

`cargo test` uses the small streams of `tests/data`, and compares the inverse transforms with hashes of the output of libvpx. The other tests are ignored, because each needs a variable. `cargo test -- --include-ignored` runs them all:

- `XMF_REFERENCE_LIBRARY`: path of an `xmf.dll` that uses libvpx, to compare both decoders on valid and damaged packets.
- `XMF_VP9_VECTORS`: folder of the libvpx test vectors, see `tests/decoding/main.rs`.
