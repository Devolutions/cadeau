# Porting notes

## Color functions

`Xpp_RGBToYCbCr420_8u_P3AC4R` and `Xpp_YCbCr420ToRGB_8u_P3AC4R` are in the crate `xpp-ffi-ycbcr`, which the static library `xpp`
uses too. As in C, a step can be negative, for rows that go up in memory, or shorter than a row. Null pointers give
`XppFailure`. The colors are computed by `xmf-color`, which has its own notes.

`Xpp_RGBToYCbCr444_8u_P3AC4R` and `Xpp_YCbCr444ToRGB_8u_P3AC4R` are new, for images whose planes all have the same size, such as
those of VP9 with the profile 1.

`tests/color.rs` compares them with the C functions of another library:

```powershell
$env:XMF_REFERENCE_LIBRARY = "path of xmf.dll"; cargo test --release -p xmf-ffi --test color -- --include-ignored
```

## Recorder

How this crate and `xmf-record` replace `XmfRecorder.c`, `XmfWebM.c`, `XmfFile.c`, `XmfString.c` and `XmfTime.c`. `xmf-record` has the recorder
itself, without `unsafe` and without files, clocks or keys of its own, so that it also works in a browser. This crate gives them to it.

### Mapping

| C | Rust |
| --- | --- |
| `XmfRecorder_*` | `recorder.rs`, with the same exported functions |
| `XmfWebM_*` | `Recording` in `recording.rs` of `xmf-record` |
| `XmfWebMWriter_*` | `RecordingWriter` in `writer.rs` of `xmf-record` |
| `XmfBipBuffer_Share` | `BipBuffer::clone` of `xmf-stream` |
| `XmfTimeSource`, `XmfTime_GetTickCount` | `TimeSource` in `time_source.rs`, with the same clock on each system |
| `XmfConvertToUnicode`, `XmfFile_Open` | `path.rs`, `destination.rs`, `std::fs` |

Nothing used these, and no header declared them outside of `libxmf`:

- the rest of `XmfFile.c` and `XmfString.c`, `XmfWebM_FrameCount` and `XmfWebM_Duration`;
- `XmfRecorder_Update`, `XmfRecorder_SetDirectory`, `XmfRecorder_IsEnabled` and `XmfRecorder_SetEnabled`. They were not in
  `XmfRecorder.h`, nor exported on Windows, but Linux and macOS exported them by accident.

### Behavior kept

- The first frame is encoded at once, for one frame duration. The next ones are encoded when another frame or a timeout
  comes. The recording is thus late by up to one frame duration.
- In WebM without sound and events, each frame starts where the last encoded one ends. So a frame that comes after the picture
  was still is shown too early, by the length of this still moment, and the file is shorter than the recording. With changes at 0, 40,
  80 and 120 s, and the end at 150 s, they are shown at 0, 0.1, 40.3 and 80.3 s, and the file ends there. Ours and the C recorder gave
  the same times.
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
- After an error in the output, nothing more is recorded, even if there is space again. No function that the C code has reports it.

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

### Errors

`XmfRecorder_GetError` is new, and tells why nothing more is recorded. `RecordingWriter` keeps the first error, since the next ones come
from it. Only errors that make the output unusable count: when a muxer refuses one frame, the recording goes on, as before.

After an error, the recorder no longer encodes, and `XmfRecorder_GetTimeout` only follows the minimum frame rate. This changes no file. A
file with too many pictures still gets its index. `XmfRecorder_UpdateAudio` and `XmfRecorder_AddEvent` then return false.

The tests use `/dev/full` on Linux, and a lock on the file on Windows.

### Codecs

`XmfRecorder_SetCodec` is new. VP8 stays the default, with the settings and the output of the C recorder.

To add a codec: a value of `Codec`, an implementation of `FrameEncoder` and its track in `xmf-media/src/encoder.rs`. The header is
made from the first packet, since AV1 needs it for its codec private data. `Container` chooses between WebM and MP4.

AV1 has up to 4 threads, but at most half of the processors. Only frames with many changes use them. A key frame then
takes about half of the time, and has about 2% more bytes. The colors and the bitrate are the other settings: `xmf-av1` is made for screens and has no speeds. A file has
the sequence header of its first picture. After a change of size, the next key frame has another one, which players use.

H.264 is in MP4, with CABAC, the settings for screens and the rate control that keeps the quality. The muxer keeps a frame until the next
one, which tells its duration. In a buffer, it is encoded again after 200 ms if there is no other, when the application calls `XmfRecorder_Timeout` as often as
`XmfRecorder_GetTimeout` tells. Without sound and events, a file has all its frames after each call of `XmfRecorder_Timeout`. The file has the date, as in WebM. Players do not support frames of more than 6 hours, so a picture that stays is encoded
again every 5 hours. After 41 days, this is taken as an error of the clock. `XmfMp4_Remux` repairs a file that was interrupted, and gives a
stream an index. It returns the values of `XmfWebMMuxer_Remux`.

VP9 has speed 6, one thread, one tile column, and a highest quantizer of 50 - 2 x quality. The encoder of `xmf-vp9` always has a
constant bitrate. Without this limit, it uses less than half of the bits of VP8 for a recording with quiet moments, and leaves
the text blurred after a change of the whole screen. With it, such changes can exceed the bitrate, as they already do with VP8. When
the whole screen changes each second, VP9 takes 1.3 times as much as VP8 at quality 5, and 1.8 times at quality 10, for a better
picture.

Measured on 2026-12-30 with one thread on a performance core of a Core Ultra 9 285HX, 10 frames per second at most, and quality 5.
Time is the mean and the 95th percentile, in ms per frame. PSNR is the one of the luma: mean, and lowest 5% of the frames.

| Content | Settings | Time | kbit/s | PSNR |
| --- | --- | --- | --- | --- |
| Recording of 1920x1200, 236 frames in 57 s | VP8 | 16 / 31 | 536 | 44.0 / 29.8 |
| | VP9, speed 4 | 49 / 123 | 547 | |
| | **VP9, speed 6** | 24 / 74 | 431 | 44.5 / 38.0 |
| | VP9, speed 9 | 16 / 42 | 512 | 43.9 / 37.5 |
| | VP9, speed 6, no quantizer limit | | 206 | 35.3 / 27.2 |
| Made-up desktop of 1920x1080 | VP8 | 15 / 20 | 584 | 32.7 / 29.3 |
| | **VP9, speed 6** | 15 / 24 | 816 | 42.2 / 39.4 |
| Another page of text each second | VP8 | 17 / 35 | 1592 | 25.1 / 22.9 |
| | **VP9, speed 6** | 18 / 73 | 2072 | 35.4 / 33.5 |
| Moving picture in a window | VP8 | 16 / 21 | 608 | 32.0 / 29.4 |
| | **VP9, speed 6** | 20 / 31 | 710 | 38.2 / 36.1 |
| Moving picture on the whole screen | VP8 | 23 / 29 | 1249 | 32.4 / 32.0 |
| | **VP9, speed 6** | 64 / 71 | 845 | 34.2 / 34.2 |

The PSNR of VP8 comes from speed 4, which the automatic speed chooses here: the sizes are the same. For the recording at the other
ends of the quality, VP9 gives 38.9 dB at 269 kbit/s for quality 1, and 49.3 dB at 647 kbit/s for quality 10. VP8 gives 34.8 dB at
274 kbit/s, and 51.1 dB at 877 kbit/s.

The VP9 encoder takes 34 MB for 1920x1200, and the VP8 encoder 20 MB. For the first recording above, VP9 takes 10% of a core, and VP8
6%. With 2 threads, a frame takes 19 ms instead of 25 on average, and with 4 threads 16 ms, for files that are 2% larger. One thread is
the setting, since it suits a server with many recordings, and VP9 is only slow when the whole screen moves.

### Key frames

By default, the recorder forces a key frame every 15 x frame rate frames, like the C recorder, and the VP8 encoder adds one after 128
frames. A screen that changes little gets few frames, so key frames can be minutes apart.

`XmfRecorder_SetKeyFrameInterval` is new, and limits the time instead. A frame is encoded when its duration is known: it becomes a key
frame if the next one would come too late. Only a frame that stays longer than the interval exceeds it. The encoders no longer add key
frames after a number of frames.

`XmfRecorder_SetMaxFrameInterval` is new, and encodes the last picture again after some time without a change. This alone is not
enough for Media Source: it does not know how long the last picture of a WebM cluster lasts, so there can still be a hole before each
key frame, since it starts a cluster. The recorder then writes the picture twice there: as the last frame of the cluster, and 1 ms later
as the key frame. The muxer also starts a cluster after 30 seconds without a key frame, hence there is always one before. MP4 fragments
have exact durations, and need none of this. In Chromium 156, none of 750 random live streams had a hole. When the picture was only
repeated, 35 of 200 had some.

Size of the first recording above, in KB:

| Interval | VP8 | VP9 |
| --- | --- | --- |
| Default | 3744 | 3000 |
| 10 s | 3853 | 3202 |
| 5 s | 3975 | 3933 |
| 2 s | 4048 | 4693 |

10 seconds is a good choice for recordings where the user seeks.

### Color of each pixel

`XmfRecorder_SetChromaFormat` is new. With `XMF_RECORDER_CHROMA_444`, VP9 keeps the color of each pixel (4:4:4, profile 1). The default is
4:2:0, like in the C recorder. `XmfRecorder_Init` refuses 4:4:4 for the other codecs, instead of recording in 4:2:0 without a word. The
bitrate and the quantizer limit are the same for both formats.

Measured on 2026-12-30 with quality 5 and a real recording of 1920x1200: the file is 24% larger (3810 KB instead of 3072), and recording takes
36% more time. Other measurements of the encoder alone gave 37 to 69% more time. Small red, blue and purple text is dark in 4:2:0, and has its
color in 4:4:4.

Chromium 156 plays such files, and live streams with a new size, with `codecs="vp9"` or `codecs="vp09.01.10.08"` in Media Source. It decodes
them in software. FFmpeg has the right format, `yuv444p`. Safari was not tested, and probably cannot play them.

### Cues at the start

`XmfRecorder_SetCuesFirst` is new. It keeps 32 KB before the frames for the cues, which only have key frames. Without it, the cues are
at the end, and also have the clusters that do not start with a key frame, like with the C recorder. The room is only filled at
the end of the recording. If the application stops before, the file has no cues, as without this option, and a repair adds them.

### Size changes

`XmfRecorder_SetResizeMode` is new. By default, the size of a recording stays the same, like in the C recorder. The other mode follows
the size of the frames: the next frame to encode gets a new encoder, thus a key frame, and the bitrate for its size. Frames that
are replaced before they are encoded cost nothing, even if each one has another size. The muxer and the timestamps go on, so other
tracks, such as sound, would not notice.

The sizes are rounded up to even numbers, with a copy of the last column or row. The hardware VP9 decoder that Chromium 156 used on
the test computer refuses odd sizes. Chromium only goes back to its software decoder at the start of a file, so an odd size after an even
one stops the playback.

The header has the size of the first frame. Tested on 2026-12-30 with VP8 and VP9, in files and through Media Source: Chromium shows
each size, also after a seek, and FFmpeg decodes them all. Another size in the header, the largest one, made no difference. FFmpeg scales
a converted video to the size of its first frame, without keeping the proportions, unless the command has its own filters:

```
ffmpeg -i in.webm -vf "scale=1920:1080:force_original_aspect_ratio=decrease,pad=1920:1080:-1:-1" out.mp4
```

One size for the whole file, with a scaled picture, would work everywhere, but text stays blurred when a session starts with a small
window: 28 to 32 dB for a screen of 1920x1200 scaled to 800x500 or 1280x800 and back, while the recorder itself gives about 44 dB.

### Sound

`XmfRecorder_SetAudioFormat`, `SetAudioBitRate` and `UpdateAudio` are new. The sound is encoded with `xmf-opus`, at 48 kHz, in packets of
20 ms. Without a call to `SetAudioFormat`, nothing changes.

**Times of the pictures.** With sound or events, and always in MP4, a picture has the time when it came, and the first one is at 0 ms instead of 1 ms.
In WebM without them, it starts at the end of the previous one, like with the C recorder.

**Times of the sound** (`audio/sound` of `xmf-record`). The number of samples is the clock, and the times that come with them correct it:

| Difference | Correction |
| --- | --- |
| 5 ms or less | none |
| up to 40 ms on average, or 200 ms once | the speed changes by at most 0.05 % |
| more, sound late | silence |
| more, sound early | the samples that overlap are dropped |

In a simulation of 8 hours with a device that is wrong by 50 millionths, at 44.1 and 48 kHz, the sound was never more than 7.2 ms away. It
would be 1.4 seconds without the correction.

**Resampler** (`audio/resampler.rs` of `xmf-record`). It is here and not in `xmf-opus`, because it follows this clock. At 48 kHz, samples do not change until
the speed does. Tests ask for an error under -75 dB up to 75 % of the bandwidth.

**Gaps** are never holes in the file, up to one hour. With a hole of 3 seconds, Chromium 159 and FFmpeg play all the sound after it 3 seconds
too early (tested on 2026-12-30). After one second of silence, the packets are not encoded but always the same, and the encoder starts
again after them. In a test, its final state was the one of the decoder for each packet. A gap of more than one hour, such as a computer that
slept, is a hole: one call must not write hours of silence.

**Order** (`interleave.rs` of `xmf-record`). A picture waits for the sound before it, for one second at most. Then silence takes its place. A picture that stays
for one second is encoded again, because players of live streams stop at the last picture. The last picture is there again at the end.

**MP4.** `RecordingWriter` gives the header of the stream, then packets in order, with a time and the padding at the end, to both writers. A
picture in MP4 has its duration, which is only known with the next one here. A live stream cannot have it earlier: a shorter duration makes
a hole, where players stop. So a new picture is encoded again after 200 ms, and with sound, a still one every 200 ms: a player would otherwise be one second
late. The fragments of a live stream
have 100 ms at most. Files keep fragments of one second.

Without sound and events, the first picture of a live stream is encoded again after 1 ms, so that it leaves at once: a server then sees that the
recording works, even if the screen never changes. Nothing is encoded again at the end, since the last picture of an MP4 file has a duration. One that
stays for more than 5 hours is there several times, because players do not support much more.

### Events

`XmfRecorder_SetEventsEnabled` and `AddEvent` are new. The events are the cues of a text track, `D_WEBVTT/METADATA`, with the name "Events".
The kind is the identifier of the cue. An event lasts one second in the file, since some programs ignore a text without a duration.

**Times.** Pictures have their real times, as with sound. An event never makes a picture late: if its time is before what is already
written, it gets the time of the last packet. With events or sound, the blocks of a file are in the order of their times
(`has_sorted_blocks`).

**A still screen.** The muxer only writes a text with the next picture, so that key frames start clusters. The last picture is encoded again
500 ms after an event that no picture follows, then the output is flushed. The program can then stop without losing the event. With sound
whose device gives nothing, the picture also waits for the silence, and this takes up to 2 seconds. Without events, nothing is encoded
or flushed.

**Memory.** At most 1 MB of events wait for a picture. When there are more, the last picture is encoded again at once. This is not possible
before the first picture, or if the codec refuses the size of the frames: `AddEvent` then returns false.

**MP4.** The events are a track of 3GPP text (`tx3g`), where both texts have at most 65,534 bytes together. A file without any event has no such
track. When an event must be in the file, `flush_finished` of the muxer writes everything but the last picture.

**List.** A finished WebM file has the events a second time, before the index at the end, so that a player finds them without reading the whole
file. A program that changes an event in place must change it there too. `../xmf-webm/PORTING.md` has the format, and tells when there is no list. A
live stream has none. The recorder keeps the list in memory until the end: 32 MiB at most.

### Tags

`XmfRecorder_SetTag` is new. The tags are in the header of the segment, in one group about the whole file, because a program that stops
does not write what is at the end. They change neither the pictures nor their times. An empty value is refused, since `XmfWebMMuxer_Remux`
fails on a file that has one, like the original. Tags of the header stay in the files that it writes, with all the options.

MP4 has them in the first bytes, also before the frames.

### Encryption

`XmfRecorder_SetEncryptionKey` is new. See the notes of `xmf-webm` for the format, and the section about encryption below.

**Nothing in clear.** After an error, the recorder refuses to start until it gets a key that is valid, or a null one. Without a random number,
the recording does not start. The muxer refuses frames of a track that has no key although its header says that there is one, and
`XmfRecorder_GetError` then returns `XMF_RECORDER_ERROR_WRITE`. AES cannot fail once the recording has started.

**IVs.** Each recording starts at a random one of 64 bits, because the application can give the same key to several recordings.

**Sound.** With a key, all the packets have the same size, or the file would say when somebody speaks, or even what. The packets of silence get
padding for this. A gap of more than one hour is still a hole. The size of the pictures is not hidden.

MP4 has no encryption: `XmfRecorder_Init` returns false.

### Signatures

`XmfRecorder_SetSigningKey` is new. As for the encryption, after an error the recorder refuses to start until it gets a key that is
valid, or a null one. MP4 has no signatures: `XmfRecorder_Init` returns false. The track of the signatures is the last one, and is never
encrypted.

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
- VP8 uses the threads too, and gives the same packets and samples as with one. The C library ignored them for VP8. The
  recorder uses one thread for VP8 and VP9.
- The error of the last creation belongs to the whole process.
- `image_format` of `XmfVpxEncoderQuantizerRange` is new, for VP9 in 4:4:4. A `struct_size` of 12 is still accepted, and gives 4:2:0.
  `xmf.dll` written in C ignores this field, and then refuses the images in 4:4:4.
- `XmfVpxEncoder_EncodeBgra` is new. The C library could only encode the images of its decoder. For 4:2:0, the last
  column and row of an odd size are repeated before the conversion, which otherwise makes their colors pale (see `xmf-color`).
- `transparency` and `alpha_quantizer` of `XmfVpxEncoderQuantizerRange`, and `XmfVpxFrame_GetAlpha`, are new. A second encoder makes the
  frames of the alpha, always in 4:2:0. Its quantizer never changes, so that the edges do not flicker, and it never drops a frame. Both
  encoders make their key frames together, and a picture that the first one drops is not given to the second one. Without this option,
  the packets are the same as before.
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

## Video decoder

`XmfVideoDecoder_*` are new. They are the C interface of `VideoDecoder` in `xmf-media`, which calls the decoders of `xmf-vp8`,
`xmf-vp9`, `xmf-av1` and `xmf-h264`, and `yuv_to_bgra` of `xmf-color`. `XmfVpxDecoder_*` did not change.

- The planes stay in the memory of the crates, without a copy. The decoder forgets them before it does anything else.
- All codecs have the limit of `XmfVpxDecoder`, 2^28 pixels. The defaults of the crates are lower.
- H.264 pictures can come in another order than their packets. The next picture gets the smallest time that waits. After an error,
  the pictures before the damaged one get their times, and the others are forgotten.
- The colors of the file only count when the stream does not tell its matrix. The range of such a stream does not count either when
  the file tells one: encoders write the studio range when nobody told them the colors.
- `XmfVideoDecoder_DecodeWithAlpha` has a second decoder for the transparency of VP8 and VP9, which WebM stores as another packet
  (`BlockAdditions`, with the ID 1). As in Chrome, a frame without this packet is opaque, and there is no picture when only one of the two
  packets has one, or when their sizes differ. The previews stay opaque.
- After a panic, the decoder starts again with a new state, and the call gives `XMF_DECODE_ERROR_INTERNAL`.

`tests/video_decoder.rs` uses the test files of the codec crates, and recordings of all codecs. One test damages packets in many ways. For
a longer run:

```powershell
$env:XMF_FUZZ_COUNT = 5000; $env:XMF_FUZZ_SEED = 7; cargo test --release -p xmf-ffi --test video_decoder damaged
```

## Editing WebM files

`XmfWebM_CutFile`, `XmfWebM_JoinFiles` and `XmfWebM_SplitFile` are new. They call `cut_file`, `join_files` and `split_file` of `xmf-webm`,
see its notes.

When the name of the output ends with `.mkv`, `.mka`, `.mks` or `.mk3d`, these functions, `XmfWebM_RepairFile` and `XmfWebM_ShortenFile` copy
all that a Matroska file has, like the command line tool (`FileOptions::from_output`). `XmfWebMMuxer_RemuxEx` has the flag
`XMF_WEBM_REMUX_KEEP_MATROSKA` for it and does not look at the name, since `XmfWebMMuxer_Remux` must do the same as in libxmf.

`XmfWebM_GetLosses` is new, and has the values of `XmfConverter_GetLosses`. It lists the tracks that the reader of these functions leaves out
(`left_out_of_webm`), and compares the chapters with those that `Reader::new_complete` finds.

`XmfWebM_ConvertContainer` is new too, and calls `convert_file_to_webm`. The kind of container is an argument, so that others can be added.

`XmfWebM_ExtractTrack` and `XmfWebM_GetTrackExtension` are new, and call `extract_track_to_file` and `RawFormat::of` of `xmf-webm`.

The functions of `XmfWebMChanges` are new, and call `Changes` of `xmf-webm`. As with `cadeau edit`, tags are added to those of the file, while
chapters replace them. A tag can only be about the whole file, since the numbers of the tracks are not the same for each way to read a file.

## Editing MP4 files

`XmfMp4_CopyFile`, `XmfMp4_CutFile`, `XmfMp4_JoinFiles` and `XmfMp4_SplitFile` are new. They call the functions of `xmf_mp4::file`, see the
notes of `xmf-mp4`. The error codes are the ones of WebM files. `XmfMp4_Remux` does not change.
`XmfMp4_WriteSegments` is new too, and calls `segment_file` of `xmf-media`.

## Checking and repairing WebM files

`XmfWebM_CheckFile` and `XmfWebM_RepairFile` are new. They call `Recovery` of `xmf-webm`, see its notes. With `XMF_WEBM_CHECK_PICTURES`, each
track has a decoder of its own, with up to 4 threads. `XmfWebMMuxer_RemuxEx` does not change: like libxmf, it stops at a damaged part, and
can still return 0.

## Copies without the still parts

`XmfWebM_ShortenFile` is new. It calls `shorten_file` of `xmf-webm`, see its notes, and decodes the packets to know what changes,
with `ActivityDetector` of `xmf-media`:

- A picture is the same as the last one that changed when no block of 8x8 samples, in any plane, has a sum of differences above 320, that
  is 5 levels per sample. An encoder improves a picture that is repeated. With VP8 at the lowest quality, some repeated pictures are above
  this limit, and the part gets less short.
- The largest sample of silence is 1, since the Opus decoder can give this forever after a sound. With `XMF_WEBM_SHORTEN_QUIET_SOUND`, it
  is 32, about -60 dBFS.
- What cannot be decoded, and pictures with transparency, count as changes.

## Live streams

`XmfLiveStream_*` are new. They call `LiveStream` of `xmf-webm`, see its notes. The name has no format, so that streams of fragmented MP4, which
the recorder makes with H.264, can be added without new functions: the first bytes tell the format.

## Sound decoders

`XmfAudioDecoder_*` and `XmfOpusDecoder_*` are new. They are the C interface of `AudioDecoder` and `OpusDecoder` in `xmf-media`, which call the
decoders of `xmf-opus` and `xmf-vorbis`. The first one keeps the format of the sound. The other only has Opus, and converts it. Both remove
the delay of the encoder and the padding of WebM.

- The times of WebM files are rounded to 1 ms, and packets that share a block have the same time. So `sound_clock.rs` of `xmf-media` counts the decoded
  samples, as long as this agrees with the times within 1 ms. When the packets come from the start without a hole, the number of samples to
  remove is then exact. After a seek or a hole, the count starts again from the time of the file.
- The delay is removed from the first packet, as in FFmpeg, and not from the time 0: the sound can start later than the file. The first
  packet that a decoder gets is the first one of the track, unless `Reset` was called before it. In that case, the sound is taken to start at 0.
- This is also the case when the first packet comes less than its own duration after the time 0. In an MP4 file that was cut without encoding
  it again, the reader leaves out a packet that starts before the first picture, so the next one is not the start of the sound. Nothing tells
  whether there was one. So when the sound really starts 1 to 19 ms late, 6.5 ms at most are still played before it, at the right time.
- An empty packet is an error. For `xmf-opus`, it is a lost packet.
- The codebooks of a Vorbis stream can have 2^20 codes and 2^22 numbers together. More gives `XMF_DECODE_ERROR_TOO_LARGE`. The largest of 88
  files from various encoders have 19413 codes and 85928 numbers, about 50 times less.
- The first packet of Vorbis has no samples, but some programs count some for it. FFmpeg counts those that there would be after another
  block, and often writes a delay of the same duration. mkvmerge counts a quarter of the block, without a delay. The time of the second
  packet tells which one it was. When it is in the same block as the first one, only the next block tells it: the times of the sound then
  change once, by a quarter of the first block: 1.3 ms for the usual files at 48 kHz, and 16 ms at 8 kHz. No sample is lost or added.
- After a damaged packet of Vorbis, the next one gives no samples, as after a seek: it would be added to a block from another place.
- mkvmerge does not write where the sound of a Vorbis track ends, so that there can be some silence after it.

`tests/audio_decoder.rs` and `tests/opus_decoder.rs` have tests with damaged packets too, with the same two variables.

## WebP

`XmfWebP_*` are new. They call `xmf-image`, like the functions for PNG. The special cases of the step of PNG do not exist: 0 and negative
steps are errors. `XmfWebP_SaveMemory` allocates the file like the pixels of a loaded image, so that `XmfImage_FreeData` can release both.

## JPEG

`XmfJpeg_*` are new, and are like those of WebP. `XmfImage_SaveFile` returned false for a `.jpg` name: now it saves a file with the quality
90.

## AVIF

`XmfAvif_*` are new, and are like those of JPEG. `XmfImage_LoadFile` and `XmfImage_SaveFile` returned false for an `.avif` name: now files
are saved with the quality 90. The limit of 1 GiB is for the pixels before the crop too.

## MP4 reader

`XmfMp4Metadata_*` are new. They call `Description` of `xmf-mp4`. What did not change is not written again, so that a copy keeps what this type does not
have, such as tags in an unknown form.

`XmfMp4Reader_*` are new. They call `Recording` and `Frames` of `xmf-mp4`, with the structures and errors of `XmfWebMReader`. Sound
and events are tracks, and an event is given as the WebVTT cue that it is in WebM. The frames of the video have their parameter sets, so
it has no private data. The index is only read when the file is opened, so there is no `Refresh`.

`tests/mp4_reader.rs` has a test with damaged files, with the same two variables.

## Previews

`XmfPreview_*` are new. They are the C interface of `Preview` in `xmf-media`. There, `VideoFile` gives the packets of a WebM or MP4
file, `VideoDecoder` decodes them, and `scale_bgra` of `xmf-color` makes the picture smaller. The last picture of the decoder is
kept, so that several times with the same key frame are only decoded once. The first picture that is not empty is searched in a copy
with a side of 160 pixels, so that it does not depend on the size that the caller wants.

`XmfPreview_SaveClip`, in `clip.rs` of `xmf-record`, encodes such pictures with VP9, and writes them with the writer of the recorder. For 12 pictures of a screen with
the same quality, VP8 was faster, but made files that are 12 to 25 % larger. When a picture is damaged, or when its packet has none, the last one stays. The output cannot be the recording: on Windows, a
try to open it without sharing tells this, and elsewhere its device and inode.

`XmfPreview_OpenWithKey` gives the key to `VideoFile`, with the trait `FrameCipher` of `xmf-webm`, so that `xmf-media` has no AES. A clip
of an encrypted recording has the same key and key ID, and new IVs. If the key is missing then, there is no clip, instead of one in clear.

`tests/preview.rs` has a test with damaged files, with the same two variables.

## Encryption

`encryption/` has the keys, and `XmfWebM_ChangeKey`. AES-128 is in the crate `xmf-aes`, which the command-line tool uses
too. It comes from `picky`, and `cipher` is only there to call it.
This is all behind the feature `encryption`, which is on by default: without it, all the functions exist, but they fail.

- The feature `zeroize` of `aes` erases the key when it is not needed any more. The key is in a box, since moving it would leave copies.
  The functions read the key of the caller where it is. The compiler can still leave parts of it on the stack.
- `Key` and `FileKey` show nothing with `Debug`, and no error has the key.
- `XmfMp4_ChangeKey` and `XmfMp4_GetKeyIds` are in `mp4_edit.rs`, with the error codes of WebM files. A wrong key cannot be told: MP4 files have
  nothing that would be wrong then. See the notes of `xmf-mp4`.
- `XmfWebM_ChangeKey` refuses an old key for a file that is not encrypted: the caller is wrong about this file. It also refuses a file
  whose tracks have several keys.

`tests/encryption.rs` makes recordings with all the codecs, and reads them. The tests of `xmf-aes` have the results of NIST (SP 800-38A).

Chromium 156 plays the files with Clear Key, from `src` and through Media Source, with all their pictures and sound. OpenSSL decrypts
the packets that FFmpeg takes out of them to the same bytes as this library. FFmpeg 9.1 cannot decrypt WebM itself.

Until 2026-12-31, encrypted files lost data when they were not played through Media Source: all the sound with a bitrate such as
30000, most of it after `XmfWebM_ChangeKey` on a normal recording, and the pictures after an event, up to the next cluster. The notes of
`xmf-webm` tell why. `XmfWebM_ChangeKey` repairs these files, also with the same key and the same ID.

## Signatures

`signature/` has the keys, and `XmfWebM_GetPublicKey` and `XmfWebM_CheckSignature`. Ed25519 and SHA-256 are in the crate `xmf-sign`, and come
from `picky`. The notes of `xmf-webm` have the format. This is all behind the feature `signatures`, which is on by default: without it,
all the functions exist, but they fail with `XMF_WEBM_ERROR_UNSUPPORTED`, and `xmf.dll` is 1.33 MB smaller.

- Copies of the private key can stay in the memory of the program. The header tells it.
- Keys of small order are refused, as are signatures made with them.
- `SigningKey` does not show the key with `Debug`.
- `XmfWebM_CheckSignature` fills the structure after an error too: a file that somebody changed is still right up to a time.
- The converter, the redactor and the clips of a preview write no signature, and leave out those of the input.

`tests/signature.rs` makes signed recordings with all the codecs, then changes and copies them. The tests of `xmf-sign` have the results of
RFC 8032 and FIPS 180-4.

## Converter

`XmfConverter_*` are new. They are the C interface of `Converter` in `xmf-media`, which is a `Rewrite` that encodes every group. Each part of the recording has its own encoder.

- The new file is WebM, MP4 or Matroska. Its name tells which one, or `XmfConverter_SetFormat`; with another name, H.264 goes to MP4 and the
  others to WebM. MP4 can have all four codecs, with the same packets as WebM. H.264 in WebM is refused before anything is written.
- A Matroska file keeps all the tracks, chapters and attached files. From a WebM or Matroska file, `Reader::new_complete` gives them, and
  compressed subtitles stay compressed. From an MP4 file, they are those of `movie_to_matroska` (`repackage/to_matroska.rs`), which gives all
  the packets except those of the video. H.264 has the same form as in MP4: each key frame has its parameter sets.
- The covers of an MP4 file, and the attached pictures of a Matroska file, become the covers of a new MP4 file. The redactor leaves them out,
  since they can show what has to be hidden, and `XmfRedactor_DropTracks` must accept it.
- H.264 is also read from Matroska files. Pictures that are not in the order of their times are refused, as in MP4 files.
- The settings of the encoders are those of the recorder, but VP8 has a fixed speed, so that the same recording always gives the same file.
- The samples go from the decoder to the encoder without a conversion, and the new file tells the same colors. When a recording tells
  nothing, the new file tells BT.709 with the full range, which is what older versions of the recorder wrote without telling it.
- The primaries and the transfer function stay too. When a recording does not tell them, a file in AV1 tells the usual ones of its matrix:
  without them, Chromium shows it as BT.709.
- Times that go back in a damaged recording are `XMF_WEBM_ERROR_INVALID_FILE`, and not a write error.
- Pictures with more than 8 bits, 4:4:4 for another codec than VP9, and colors that the codec cannot tell are converted to those of the recorder.
- The first size stays as it is. Later ones, and all those of H.264, are rounded up to even ones, as in the recorder.
- The bitrate depends on the size of the pictures and on the settings, and not on the recording.
- The new file has the date of the recording, in seconds for MP4. A WebM file from an MP4 file without a date gets the time of now.
- `XmfConverter_Run` has the first callback of the library. It is called on the same thread. `cadeau` and .NET keep a panic or an exception of the application, stop the
  conversion, and raise it again after it.
- H.264 encoders add key frames when the whole screen changes, so there can be more than the interval asks for.
- Encrypted recordings must be decrypted first.
- `rewrite_file` changes the sound and the events of an MP4 file to the tracks and packets that they would be in WebM, and back
  (`extras.rs`). An MP4 file gets the first sound in Opus, the first WebVTT track for programs, and the tags about the whole file whose
  names are all different. From the MP4 files of other programs, only the same tracks are copied. `XmfConverter_GetLosses` tells the rest, and needs the name of the new file for that. The title of a WebM file becomes the tag `TITLE`.
- When the sound of a WebM file starts after the first picture, the MP4 file has silence before it, since some players ignore a gap there.
- When sound or an event comes before the first picture, this picture starts with it in the MP4 file, and lasts until the second one. An edit list could keep its
  time, but Media Foundation ignores it, and the sound would then be early. All the other times stay.

### Threads

Several threads convert parts of the recording at the same time (`rewrite/parts`), each with its own decoder and encoder. The calling thread
reads the recording, writes the new file and tells the progress.

- A part starts at the first key frame that is at least 60 seconds after the start of the last one. This only depends on the recording, so
  the new file is the same with any number of threads. Only the IDs of tracks and the date can change, as between two runs with one
  thread: when the recording has none, the new file gets random IDs and the time of now. MP4 files have no IDs. Shorter parts would start
  more encoders: with 30 seconds, AV1 files were 22% larger.
- By default, there are half as many threads as processors, 8 at most, and fewer when the decoders and encoders would need more than 2 GB,
  or 500 MB in a 32-bit process.
- The packets that wait to be decoded or written have a limit too: 256 MB each, or 64 MB in a 32-bit process. At the limit, the reading
  waits, or only the first part goes on.
- When the recording is only one part, VP8 and AV1 use up to 4 threads inside their encoder, with the same packets for any number. The frames of
  AV1 are always cut for 4 threads then, and for one when there are several parts. VP9 and H.264 use one.
- A size of the pictures is odd or even as with one encoder: the first reading finds the sizes in the key frames.

Measured on 2026-12-31 on a computer with 24 processors that other programs also used, so the times are not exact:

| Recording in VP8 | New codec | 1 thread | 8 threads | Memory with 8 |
| --- | --- | --- | --- | --- |
| Screen of 1920 × 1200, 5 pictures per second, 10 minutes | VP8 | 75 s | 15 s | 383 MB |
| | VP9 | 117 s | 23 s | 510 MB |
| | AV1 | 119 s | 26 s | 525 MB |
| | H.264 | 89 s | 21 s | 457 MB |
| The same six times, one hour | VP8 | 430 s | 65 s | 389 MB |
| | VP9 | | 101 s | 529 MB |
| | AV1 | | 107 s | 568 MB |
| | H.264 | | 86 s | 468 MB |
| Moving test image of 1280 × 720, 30 pictures per second, 5 minutes | VP8 | 105 s | 21 s | 207 MB |
| | VP9 | 139 s | 28 s | 261 MB |
| | AV1 | 150 s | 37 s | 243 MB |
| | H.264 | 62 s | 19 s | 222 MB |

With one thread, the encoder takes 69 to 88% of the time, and the decoder 9 to 27%. Ten minutes have about 10 parts and 5 minutes only 5, so 8
threads cannot all work until the end.

In a 32-bit process, a recording in 4K used 374 MB for VP8 and 466 MB for AV1 with the automatic number of threads, and up to 1,054 MB with 8.

## Redactor

`XmfRedactor_*` are new. They are the C interface of `Redactor` in `xmf-media`, which is a `Rewrite` that fills the areas before the
pictures are encoded again.

- A part of the recording is a group: from a key frame to the next one. A group before an encoded one is encoded too when it can have
  frames that are not shown, up to 250 pictures before: an encoder can put what comes next in them (`encode_what_shows_next`).
- The finished file is read again before it gets its name, and the areas are measured. Inside of an area, 16 pixels from its sides, a
  sample can be 16 levels from black. Encoders usually make 2. After strong colors, VP8 and AV1 make up to 20 for one or two samples, so 4
  samples of a plane can be 24 levels from it, if they are not more than 1 in 100. The average of a smaller area can be 32 from it, and encoders make up to 13.
- The list of the events at the end of the copy is compared with its events, with `check_event_list` of `xmf-webm`. The muxer makes it only from
  what it writes, so this should never fail. It reads the events, and not the pictures.
- During the time of an area, a picture that is like the last one that stayed is left out, unless it is a key frame or hides other areas. "Like"
  means that no block of 8x8 samples differs by more than 880 in total, and that the average is at most 2 (`PictureBuffer::is_like`). Encoders
  improve a still screen with each picture. With a quality of 3 or more, 11 of 7680 pictures had a larger difference from that. A grey text
  cursor makes 897 or more, and a letter 1208.
- An area that hides nothing is an error, since the application is wrong about the recording.
- Black is the only `style` that leaves nothing of the content, and the only one that is checked. It is filled before the other styles, so that a
  blur never sees what is under it, and once more after them.
- `SilenceSound` replaces Opus packets by silent ones with the same duration, without encoding anything. The packets of a time and one more on
  each side are silent, since a decoder mixes the end of a packet with the next one. In an experiment with speech, the 20 ms after the silence
  had the hidden words at -27 dB without this, and -81 dB with it. The check of the copy finds the packets again.
- Files that are encrypted or have several videos are refused: something would be lost, or stay, without a warning. So are MP4 files of other
  programs with sound in AAC, a second sound, subtitles or chapters, unless `XmfRedactor_DropTracks` accepts to lose them. It is the
  same for attached files and SRT subtitles of Matroska files.
- Pictures with more than 8 bits are refused before the work starts, from the first one.
- Transparent pictures are refused if there is an area, unless `XmfRedactor_DropTransparency` accepts to lose this. Chromium gives a layer
  with the transparency to each picture that it records from a canvas, also when all is opaque, so `XmfRedactor_Run` first decodes these
  layers. If they are opaque, none of them is in the copy. They are not always 255 after the encoder: the lowest sample was 246 in
  recordings of opaque canvases, so a block of 8x8 is opaque from an average of 250, if no sample is below 239.

## Remote desktops

`XmfH264Encoder_*` and `XmfH264Joiner_*` are new. They are the C interface of `xmf-desktop`: `src/h264.rs` checks the pointers and the sizes, and
turns the settings into those of the crate. Nothing in them knows how the packets travel.

- The errors are those of `XmfDecodeError`, also for the encoder. A setting that is not valid gives no encoder.
- 0 is the usual value of each setting, so a structure of an older program, which is shorter, can be accepted later.
- `XmfH264Joiner_TakePicture` keeps a reference to the picture of `XmfVideoDecoder`, so it costs no copy.
- Without the feature `h264`, `src/h264_absent.rs` has the same functions. They return an error, or no object. A test compares the two files.

`XmfVideoDecoder_ToBgraAreas`, `_SetLowDelay` and `_GetCodedPlanes` are for the same use. The decoder works as before without them.

## WebM reader and writer

`XmfWebMReader_*` and `XmfWebMWriter_*` are new. The first ones call `Reader` of `xmf-webm`, see its notes. The writer is `WebmFile` in
`webm_file.rs`, over the `Muxer` of `xmf-webm`:

- It refuses a frame that is older than the previous one of its track, or than the last picture. The muxer does not compare the
  sound that it holds. A picture can be older than this sound: files made by FFmpeg need it, since their Opus frames come a few
  milliseconds early. The muxer puts them in order, since Media Source in Chromium refuses files that are not.
- The private data of VP9 and AV1 comes from the first frame of the track, so the header waits for it, and the frames of other tracks
  with it. With VP9, where this data is optional, this stops after one second. An AV1 track that never gets a frame does not stop the
  other ones: it gets private data without a sequence header.
- A language that is not three letters, such as `fr-CA`, goes in `LanguageBCP47`, with `und` in the older field.
- The duration of a frame is not stored: the format only allows it in a `BlockGroup`, that players support less well than a
  `SimpleBlock`. It only counts for the duration of the file.
- The index only has key frames.
- Text has the same order as sound. It does not count for the duration of the file, since it can last longer than the picture.
- Tags that come before the header is written are in it. The other ones, and all the chapters, are at the end of the file.
- A tag with an empty value is refused, since `XmfWebMMuxer_Remux` fails on a file that has one, like in libxmf.
- The reader gives the tags as one list, without those about chapters or about other tags. The Rust crate has everything.
- The reader converts the H.264 frames of Matroska files with `DecoderConfig` of `xmf-mp4`, so that they are like those of
  `XmfMp4Reader`. When the private data of the track is not valid, the codec is "other" and the frames stay as they are.
- Nothing writes an attachment to a folder, since its name can be a path that the maker of the file chose. The caller reads it in
  pieces, and chooses a name.

## Features

Each optional codec or format is a feature, on by default. `XMF_FEATURES` in CMake chooses them. A feature never removes a function, so that
all the libraries have the same exports, and an application can load any of them:

| Without | What fails |
| --- | --- |
| `av1` | `SetCodec` of the recorder and of the converter return false. `XmfVideoDecoder_New` returns null. The functions for AVIF images return false. |
| `h264` | The same for H.264. `XmfMp4Reader_*` and `XmfMp4_Remux` do not need the codec. |
| `opus` | `XmfRecorder_SetAudioFormat` returns false. `XmfOpusDecoder_New` and `XmfAudioDecoder_New` return null. `XmfRedactor_SilenceSound` returns `XMF_DECODE_ERROR_UNSUPPORTED` for a file with sound. |
| `vorbis` | `XmfAudioDecoder_New` returns null. |
| `webp`, `jpeg` | The functions for these images return false. |
| `encryption`, `signatures` | See above. |

- Previews, conversions and hidden areas of a file whose codec is missing give `XMF_DECODE_ERROR_UNSUPPORTED`. Files can still be read,
  written, cut, joined and repaired. `XMF_WEBM_CHECK_PICTURES` counts such pictures as right, and all the sound is heard for
  `XmfWebM_ShortenFile`, which then removes less.
- `xmf-image` keeps the crates of WebP and JPEG without their features, for the types of the settings. The linker removes the code.
- Code that uses a missing type has another file with the same functions and a type that cannot be created:
  `opus_decoder_absent.rs`, `audio/absent.rs` of `xmf-record`, and `absent.rs` of `xmf-media`. So the callers have no condition.
- Use `-p xmf-ffi` to test some features: with `--workspace`, Cargo turns on all those that a crate needs. Tests that need a missing
  feature are ignored, and `tests/features.rs` checks the errors.

Size of `xmf.dll` for Windows x64:

| Features | Size |
| --- | ---: |
| none | 4,610 KB |
| `av1` | + 1,692 KB |
| `signatures` | + 1,012 KB |
| `h264` | + 746 KB |
| `opus` | + 598 KB |
| `webp` | + 284 KB |
| `vorbis` | + 169 KB |
| `jpeg` | + 114 KB |
| `encryption` | + 53 KB |
| all | 9,250 KB |

`signatures` only uses Ed25519, but `picky` also brings RSA and other curves into the library: no feature of it leaves them out. The
release profile in `rust/Cargo.toml` compiles them for size, which saves 280 KB. Ed25519, SHA-256 and AES are still compiled for
speed.

## Speed checks

`examples/library_speed` finds what became slower between two builds of `xmf` and `xpp`. It loads both and calls the
same C functions in each, with the same made-up pictures and sound. It needs no saved times, which would be from another
computer.

From the root of the repository, build each side in its own folder. When both use the same one, Cargo can take the first
build for the second commit:

```powershell
git worktree add ../old <old commit>
cd ../old/rust
cargo rustc --release -p xmf-ffi --lib --crate-type cdylib --target-dir target-old
cargo rustc --release -p xpp-ffi --lib --crate-type cdylib --target-dir target-old
```

Then, in the `rust` folder of the new commit, after the same two builds in `target`:

```powershell
cargo run --release -p xmf-ffi --example library_speed -- ../../old/rust/target-old/release target/release
```

- With only one library, it is compared with a copy of itself. All differences are then noise.
- `case=VP9` only measures the cases with this in their names, and `seconds=3` measures each one longer.
- Any `xmf.dll` works, such as a released one. What a library lacks is shown as "not in both libraries".
- The exit code is 2 when something is slower.

### How it decides

- Both sides take turns at each step, for example at each picture, and are first equally often. A step counts with its
  best time.
- Everything is measured in two takes. What differs by more than its limit in both, in the same direction, gets a third
  one. Something is only reported when **all three takes agree**, with the smallest of the three differences.
- The limits are 5% for the codecs, and 10% for WebM and the pixels. The images of 64x64 pixels and the cases with 4
  threads have none: they are only in the table.
- **Each take is a process of its own**, with a new copy of the libraries. Where the code and the memory are changes the
  times by a few percent, and this stays the same as long as the process. With all takes in one process, a library was
  once reported as 5% slower than itself.
- The sides change places in the second take. If the first one always had an advantage, the takes would not agree.
- What the decoders and the encoders receive comes from the crate itself, linked into the program. So it is the same for
  both sides, and an old library does not need functions to read files.

### What to know

- The encoders of VP8 and VP9 only accept pictures of `XmfVpxDecoder`. The ones of AV1, H.264 and Opus are only
  available through the recorder, so their times include the conversion of the colors and the file.
- The AV1 encoder of the recorder uses up to 4 threads for large changes, and nothing can change this.
- The VP8 encoder chooses its settings from the time that it takes, so the same library can write other bytes. The table
  tells when the sizes differ in all takes, since the times are then not for the same work.
- The functions of `xpp` use one thread.
- PNG, WebP, JPEG, AVIF and Vorbis are not measured.

### Results

On a computer that other programs used at the same time, with `seconds=0.2`, which is shorter than the default of 1:

- A library compared with itself: nothing was reported, in three runs of 90 cases. Single takes differed by up to 13%.
- Two commits where only the VP9 decoder changed, in both directions: its two cases with one thread were reported, as 6%
  to 10%, and none of the other 88 cases.

A change of less than about 8% can be missed, because all three takes must be over the limit. A warning is a reason to
look, not a proof.

### On GitHub

The workflow `speed` does this on Windows x64, Linux x64 and Linux ARM64, each Monday and by hand, and compares with the
last release. The table is in the summary of the run, with a warning for each slower case. It never blocks anything.
With `FAIL_WHEN_SLOWER`, the weekly run is shown as failed when something is slower.

To find the commit that made something slower, start it by hand with commits in between.
