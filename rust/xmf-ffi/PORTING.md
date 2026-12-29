# Porting notes

## Color functions

`Xpp_RGBToYCbCr420_8u_P3AC4R` and `Xpp_YCbCr420ToRGB_8u_P3AC4R` are in the crate `xpp-ffi-ycbcr`, which the static library `xpp`
uses too. As in C, a step can be negative, for rows that go up in memory, or shorter than a row. Null pointers give
`XppFailure`. The colors are computed by `xmf-color`, which has its own notes.

`tests/color.rs` compares them with the C functions of another library:

```powershell
$env:XMF_REFERENCE_LIBRARY = "path of xmf.dll"; cargo test --release -p xmf-ffi --test color -- --include-ignored
```

## Recorder

How this crate replaces `XmfRecorder.c`, `XmfWebM.c`, `XmfFile.c`, `XmfString.c` and `XmfTime.c`.

### Mapping

| C | Rust |
| --- | --- |
| `XmfRecorder_*` | `recorder.rs`, with the same exported functions |
| `XmfWebM_*` | `Recording` in `recording.rs` |
| `XmfWebMWriter_*` | `RecordingWriter` in `writer.rs` |
| `XmfBipBuffer_Share` | `BipBuffer::clone` of `xmf-stream` |
| `XmfTimeSource`, `XmfTime_GetTickCount` | `TimeSource` in `time_source.rs`, with the same clock on each system |
| `XmfConvertToUnicode`, `XmfFile_Open` | `path.rs`, `std::fs` |

Nothing used these, and no header declared them outside of `libxmf`:

- the rest of `XmfFile.c` and `XmfString.c`, `XmfWebM_FrameCount` and `XmfWebM_Duration`;
- `XmfRecorder_Update`, `XmfRecorder_SetDirectory`, `XmfRecorder_IsEnabled` and `XmfRecorder_SetEnabled`. They were not in
  `XmfRecorder.h`, nor exported on Windows, but Linux and macOS exported them by accident.

### Behavior kept

- The first frame is encoded at once, for one frame duration. The next ones are encoded when another frame or a timeout
  comes. The recording is thus late by up to one frame duration.
- The first timestamp is 1 ms, although the next ones count from 0.
- A frame replaces the previous one if this one lasted less than `1000 / frame rate` ms, unless it was flushed.
- While the clock is stopped or goes backward, the last frame waits. It gets a duration of 1 ms if the recording ends then.
- The time can only be set by the application if it did so before the recording started.
- `XmfRecorder_GetTimeout` returns 0 if the last update was at time 0.
- A null frame does the same as `XmfRecorder_Timeout`, but starts a recording first.
- After `XmfRecorder_Uninit`, the next frame starts another recording, which replaces the file.
- `XmfRecorder_SetFrameSize` does not restart a recording. Larger frames are ignored, and smaller ones replace the top left
  corner of the picture.
- A file without any frame is deleted. One that could not be completed is kept.
- Errors in the output during a recording are not reported.

### Differences

- Null recorders and file names are ignored.
- With a size that is not supported, `XmfRecorder_Init` fails without touching the file. The C code created it first, then
  deleted it, even if it was a previous recording.
- When the clock jumps forward by more than 292 years, the last frame gets a duration of 1 ms, and the recording goes on.
- File names can have more than 511 bytes. The C code cut them.
- Frame sizes above 65535 set during a recording are refused. The C code only kept their lowest 16 bits.
- `XmfRecorder_GetTimeout` returns `UINT32_MAX` if the clock went backward by more than 49 days, instead of the lowest 32
  bits of the time.
- The frame durations have 64 bits. On Windows, the C code gave the encoder the lowest 32 bits, which only matters above 49
  days.
- The picture starts green instead of undefined, if the first frame is smaller than the recording.

### Tests

`tests/recorder.rs` calls the C functions of this crate, or those of the library in `XMF_LIBRARY`. With the C recorder,
the tests of the differences above fail. To compare the recordings with those of the C recorder in another library:

```powershell
$env:XMF_REFERENCE_LIBRARY = "path of xmf.dll"; cargo test --release -p xmf-ffi --test recorder -- --include-ignored
```

## VP8 and VP9 functions

How `src/vpx` replaces `XmfVpxDecoder.c`, `XmfVpxEncoder.c`, `XmfVpxFrame.c`, `XmfVpxImage.c` and `XmfVpxPacket.c`. The codecs
themselves are in `xmf-vp8` and `xmf-vp9`, which have their own notes.

### Mapping

| C | Rust |
| --- | --- |
| `XmfVpxDecoder_*`, `XmfVpxEncoder_*`, `XmfVpxFrame_*`, `XmfVpxImage_*`, `XmfVpxPacket_*` | The module of the same name in `src/vpx`, with the same exported functions |
| `vpx_codec_cx_pkt_t` | `XmfVpxFrame`, shared by the packets and frames that show it |
| `vpx_image_t` | `XmfVpxImage`, with a copy of the size and format, and pointers to the samples of the decoder |
| `xmf_vpx_calc_tile_columns_log2` | `tile_columns_log2` in `encoder.rs` |
| `malloc` and `free` of the buffers of the caller | `memory.rs`, with the same functions |
| The types and constants of the libvpx headers | `libxmf/XmfVpxTypes.h`, with the same names and values |

The functions that no library exported are gone from the headers: `XmfVpxFrame_Create`, `XmfVpxImage_Create`, `_SetData` and
`_GetData`, and `XmfVpxPacket_Create`, `_SetData` and `_GetData`.

### Behavior kept

- The decoder uses VP9 for any codec other than VP8. The encoder refuses the unknown ones.
- The samples of an image belong to the decoder: they are valid until the next call to `XmfVpxDecoder_Decode`.
- A null argument gives an error without changing the last error, except that a null decoder or encoder has its own.
- A successful `XmfVpxEncoder_EncodeFrame` does not clear the last error. `XmfVpxEncoder_GetEncodedFrame` does, but keeps the
  detail.
- `XmfVpxEncoder_Flush` never gives a frame, because the encoders do not delay them. It removes the last one.
- The number of threads is between 1 and 8, and chooses the number of tile columns of VP9.
- The error of the last creation belongs to the whole process.
- The copies of `XmfVpxFrame_GetBuffer` and `XmfVpxEncoder_GetEncodedFrame` are released with `XmfVpxEncoder_FreeEncodedFrame`.
  The caller can only use its own `free` if it has the same C runtime as the library.

### Differences

- Packets and frames own their data.
- The functions of `XmfVpxFrame` accept a null frame, and return 0.
- The detail of the encoder error is 0 before the first error of the codec, and the spatial layers from 1 to 4 of VP8 frames are
  empty.
- The strides of the images can be different.
- The decoder refuses pictures of more than 268,435,456 pixels (2^28, just above 16383x16383) with `VPX_CODEC_MEM_ERROR`, and
  VP8 key frames of more than 35,651,584 pixels (8192x4352) in a packet too short to be complete with
  `VPX_CODEC_CORRUPT_FRAME`, before it allocates the picture. The encoder accepts all the sizes of the codec, and allocates
  its memory at the creation: about 10 bytes per pixel.
- If the modes of a VP8 frame do not fit in the format, even with the ones that take the least space, the encoder gives
  `VPX_CODEC_ERROR`. This is only possible close to 16383x16383.
- The decoder refuses the same damaged VP9 packets and shows the same images, but the `vpx_codec_err_t` is not always the same.
- The differences of the codecs. The main one is that VP9 streams with several tile columns, and the images decoded with several
  threads, are correct: the loop filter of the C library went through the rows in the wrong order.
- If the code panics, the function returns an error with `VPX_CODEC_ERROR`.

### Tests

`tests/vpx` calls the C functions of this crate, or those of the library in `XMF_LIBRARY`. To compare them with the C functions of
another library:

```powershell
$env:XMF_REFERENCE_LIBRARY = "path of xmf.dll"; cargo test --release -p xmf-ffi --test vpx -- --include-ignored
```

Its test of the tile columns fails with a library that has the C code, for the reason above.
