# Porting notes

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

- Null recorders and file names are ignored. The C code crashed.
- With a size that is not supported, `XmfRecorder_Init` fails without touching the file. The C code created it first, then
  deleted it, even if it was a previous recording.
- When the clock jumps forward by more than 292 years, the last frame gets a duration of 1 ms, and the recording goes on.
  In the C code, the timestamps overflowed, and all the next frames were 1 ms apart.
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
