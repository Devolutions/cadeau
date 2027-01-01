# Guide

How to record the screen, read a recording and cut it, and show a screen on another computer, in C, Rust and .NET. The [headers](../libxmf) describe all the functions.
The Rust and .NET packages have the same ones.

- **C**: install the library with `cmake --install`, then use the CMake target `xmf`. [examples](examples) has a whole program and its
  `CMakeLists.txt`.
- **Rust**: the crate `cadeau`. With its feature `dlopen`, first call `cadeau::xmf::init` with the path of the library.
- **.NET**: the package `Devolutions.Cadeau`. [examples/Guide.cs](examples/Guide.cs) is a whole program.

Pictures have 4 bytes per pixel: blue, green, red, and one that is ignored, except [for transparency](#save-pictures-with-transparency).
The recorder counts time in milliseconds. All the other functions count in nanoseconds, and Rust has `Duration`.

## Record

```c
XmfRecorder* recorder = XmfRecorder_New();
XmfRecorder_SetFileName(recorder, path);
XmfRecorder_SetFrameSize(recorder, WIDTH, HEIGHT);
XmfRecorder_SetFrameRate(recorder, 10);
XmfRecorder_SetCodec(recorder, XMF_RECORDER_CODEC_VP9);
XmfRecorder_SetKeyFrameInterval(recorder, 2000);
XmfRecorder_SetCurrentTime(recorder, 1);

bool success = XmfRecorder_Init(recorder);

for (int i = 0; success && i < 100; i++)
{
	draw(pixels, i);
	XmfRecorder_SetCurrentTime(recorder, 1 + i * 100);
	XmfRecorder_UpdateFrame(recorder, pixels, 0, 0, WIDTH, HEIGHT, STEP);
	success = XmfRecorder_GetError(recorder) == XMF_RECORDER_ERROR_NONE; // The disk can be full.
}

XmfRecorder_Uninit(recorder); // Completes the file.
success = success && XmfRecorder_GetError(recorder) == XMF_RECORDER_ERROR_NONE;
XmfRecorder_Free(recorder);
```

```rust,no_run
use cadeau::xmf::recorder::{Recorder, RecorderCodec};
use std::error::Error;
use std::time::Duration;

fn record(path: &str, pictures: &[Vec<u8>]) -> Result<(), Box<dyn Error>> {
    let (width, height) = (640, 360);
    let mut recorder = Recorder::builder(width, height)
        .frame_rate(10)
        .codec(RecorderCodec::Vp9)
        .key_frame_interval(Duration::from_secs(2))
        .current_time(1)
        .init(path)?;

    for (time, picture) in (1..).step_by(100).zip(pictures) {
        recorder.set_current_time(time);
        recorder.update_frame(picture, 0, 0, width, height, width * 4)?;
        if let Some(error) = recorder.error() {
            return Err(error.into()); // For example, the disk is full.
        }
    }
    recorder.finish()?; // Completes the file.
    Ok(())
}
```

```csharp
using var recorder = new XmfRecorder();
recorder.SetFileName(path);
recorder.SetFrameSize(Width, Height);
recorder.SetFrameRate(10);
recorder.SetCodec(XmfRecorderCodec.Vp9);
recorder.SetKeyFrameInterval(2000);
recorder.SetCurrentTime(1);

if (!recorder.Init())
{
    throw new InvalidOperationException("The recording cannot start.");
}

for (int i = 0; i < 100 && recorder.Error == XmfRecorderError.None; i++)
{
    Draw(i);
    recorder.SetCurrentTime((ulong)(1 + i * 100));
    recorder.UpdateFrame(picture, 0, 0, Width, Height, Step);
}

recorder.Uninit(); // Completes the file.

if (recorder.Error != XmfRecorderError.None)
{
    throw new InvalidOperationException($"The recording failed: {recorder.Error}"); // For example, the disk is full.
}
```

- **Full disk.** After an error, nothing more is recorded, and only `XmfRecorder_GetError` tells it. So look at it while you record, not
  only at the end. What was recorded before stays readable, and a recording can go on in another file.
- **Time.** Without `SetCurrentTime`, the recorder uses the clock of the system. To give your own times, set the first one before the
  recording starts.
- **When the screen does not change**, call `XmfRecorder_Timeout` when `XmfRecorder_GetTimeout` says so. It writes the last picture,
  which otherwise waits for the next one.
- **Seeking.** Players can only seek to a key frame. By default these can be minutes apart, so set `SetKeyFrameInterval`: 10 seconds
  is a good choice for a file.
- **New size.** By default, larger pictures are ignored after the size changes. `XmfRecorder_SetResizeMode` lets the recording follow.
- **Sound and events.** See `XmfRecorder_SetAudioFormat` and `XmfRecorder_SetEventsEnabled`. An MP4 file has them too, but old Apple devices do not play
  its sound. A finished WebM file has the text of each event twice, the second time in a list at its end: a program that changes one in
  place, without making another file, must change both.

## Record live

The recorder writes to a buffer instead of a file, and the application sends what it reads from it. `XmfLiveStream` keeps what a viewer
who comes late needs first. It takes WebM, so any codec but H.264.

```c
XmfBipBuffer* buffer = XmfBipBuffer_New(1024 * 1024);
XmfLiveStream* stream = XmfLiveStream_New(0);

XmfRecorder* recorder = XmfRecorder_New();
XmfRecorder_SetBipBuffer(recorder, buffer); // Instead of XmfRecorder_SetFileName.
```

After each picture, and once more after `XmfRecorder_Uninit` for the end of the stream:

```c
while ((size = XmfBipBuffer_Read(buffer, piece, sizeof(piece))) > 0)
{
	if (XmfLiveStream_Write(stream, piece, size) != 0)
		return false;
	send_to_viewers(piece, size);
}
```

For a new viewer:

```c
if (XmfLiveStream_GetStart(stream, &start, &start_size, &time) > 0)
	send_to_viewers(start, start_size);
```

```rust,no_run
use cadeau::xmf::{bip_buffer::BipBuffer, live_stream::LiveStream, recorder::Recorder};
use std::time::Duration;

fn record_live(pictures: &[Vec<u8>], send: impl Fn(&[u8])) -> Result<(), Box<dyn std::error::Error>> {
    let (width, height) = (640, 360);
    let mut buffer = BipBuffer::new(1024 * 1024);
    let mut stream = LiveStream::new();
    let mut recorder = Recorder::builder(width, height)
        .bip_buffer(buffer.clone()) // Instead of the file.
        .key_frame_interval(Duration::from_secs(2))
        .init("")?;

    let mut forward = |stream: &mut LiveStream| {
        let mut piece = vec![0; buffer.used_size()];
        buffer.read(&mut piece);
        send(&piece);
        stream.write(&piece)
    };
    for picture in pictures {
        recorder.update_frame(picture, 0, 0, width, height, width * 4)?;
        forward(&mut stream)?;
    }

    // What a viewer who comes now must receive first.
    if let Some(start) = stream.start()? {
        send(start.data);
    }

    drop(recorder);
    forward(&mut stream)?; // The end of the stream.
    Ok(())
}
```

```csharp
using var buffer = new XmfBipBuffer();
using var stream = new XmfLiveStream();
using var recorder = new XmfRecorder();
recorder.SetBipBuffer(buffer); // Instead of SetFileName.
```

```csharp
byte[] data = new byte[(int)buffer.GetUsedSize()];
GCHandle pin = GCHandle.Alloc(data, GCHandleType.Pinned);
buffer.Read(pin.AddrOfPinnedObject(), (nuint)data.Length);
pin.Free();

stream.Write(data);
SendToViewers(data);
```

```csharp
// What a viewer who comes now must receive first. It is null before the first key frame.
byte[] start = stream.GetStart(out ulong time);
```

For viewers in a web page, set `XmfRecorder_SetMaxFrameInterval` to 1000 and call `XmfRecorder_Timeout` while the screen is still, or the
video has holes.

A server with several threads needs one lock around the writes and the starts, or a viewer can miss a piece. `XmfLiveStream.h` tells how,
and what a web page must do.

## Decode

`XmfWebMReader` gives the packets of a file, and `XmfVideoDecoder` makes pictures of them. For MP4 files, `XmfMp4Reader` is
used in the same way.

These programs show transparent videos as opaque in C and Rust. For the transparency, call `XmfVideoDecoder_DecodeWithAlpha` or
`decode_with_alpha` with the `alpha` of the packet. In .NET, `Decode(packet)` already does it.

```c
XmfWebMReader* reader = XmfWebMReader_Open(path, &error);
if (!reader)
	return error;
XmfWebMReader_GetTrack(reader, video, &track);

XmfVideoDecoder* decoder = XmfVideoDecoder_New(track.codec, 2);
XmfVideoDecoder_SetCodecPrivate(decoder, track.codec_private, track.codec_private_size);
XmfVideoDecoder_SetColors(decoder, track.color_matrix, track.color_range);

while (XmfWebMReader_NextFrame(reader, &packet) > 0)
{
	if (packet.track != video)
		continue;

	XmfVideoDecoder_Decode(decoder, packet.data, packet.size, packet.time);

	while (XmfVideoDecoder_NextFrame(decoder, &frame) > 0)
	{
		uint8_t* pixels = malloc((size_t) frame.width * frame.height * 4);
		XmfVideoDecoder_ToBgra(decoder, pixels, frame.width, frame.height, frame.width * 4);
		free(pixels); // Use them here.
		count++;
	}
}

XmfVideoDecoder_Free(decoder);
XmfWebMReader_Close(reader);
```

```rust,no_run
use cadeau::xmf::{decoder::VideoDecoder, webm::WebmReader};

fn decode(path: &str) -> Result<usize, Box<dyn std::error::Error>> {
    const VIDEO: usize = 0; // Recordings have the video in their first track.
    let mut count = 0;
    let mut reader = WebmReader::open(path)?;
    let mut decoder = VideoDecoder::for_track(&reader.tracks()[VIDEO], 2)?;

    while let Some(packet) = reader.next_frame()? {
        if packet.track != VIDEO {
            continue;
        }
        decoder.decode(packet.data, packet.time)?;
        while let Some(frame) = decoder.next_frame()? {
            let _pixels = frame.to_bgra()?; // frame.width() x frame.height(), 4 bytes per pixel.
            count += 1;
        }
    }
    Ok(count)
}
```

```csharp
using var reader = new XmfWebMReader(path);
using var decoder = new XmfVideoDecoder(reader.Tracks[Video - 1], threads: 2);

while (reader.TryReadFrame(out XmfWebMFrame packet))
{
    if (packet.Track != Video)
    {
        continue;
    }

    decoder.Decode(packet);

    while (decoder.TryGetFrame(out XmfVideoFrame frame))
    {
        byte[] bgra = decoder.ToBgra(); // frame.Width x frame.Height, 4 bytes per pixel.
        count++;
    }
}
```

With H.264, also call `XmfVideoDecoder_Flush` at the end, and read the last pictures.

For the sound, `XmfAudioDecoder` decodes the packets of an Opus or Vorbis track. It is `AudioDecoder` in Rust.

## Thumbnail

`XmfPreview` opens WebM and MP4 files, even while they are being recorded. The first picture is the first one that is not empty.
`XmfPreview_GetPicture` gives the one of any time, and `XmfPreview_SaveClip` a short video.

```c
XmfPreview* preview = XmfPreview_Open(path, &error);
if (!preview)
	return false;

if (XmfPreview_GetFirstPicture(preview, 320, 180, &picture) == 0)
	success = XmfImage_SaveFile(image_path, picture.data, picture.width, picture.height, picture.step);

XmfPreview_Close(preview);
```

```rust,no_run
use cadeau::xmf::preview::{Preview, PreviewLimits};

fn save_thumbnail(path: &str, image_path: &str) -> Result<(), Box<dyn std::error::Error>> {
    let mut preview = Preview::open(path)?;
    preview.first_picture(PreviewLimits::new(320, 180))?.save_file(image_path)?;
    Ok(())
}
```

```csharp
using var preview = new XmfPreview(path);
preview.GetFirstPicture(320, 180).SaveFile(imagePath);
```

## Cut

This copies a part of a WebM file without encoding it again. The copy starts at the key frame before the start, so it can be a few seconds
longer than asked. Do not use it to hide something. `XmfWebMEdit.h` also joins and splits files, and `XmfWebMShorten.h` removes the parts where nothing
happens.

`XmfMp4Edit.h` does the same with MP4 and MOV files of any program and any codec: `XmfMp4_CutFile`, `XmfMp4_JoinFiles` and `XmfMp4_SplitFile`.
`XmfMp4_CopyFile` keeps only some tracks, or writes fragments for a browser. In Rust, this is `cadeau::xmf::mp4_edit`, and in .NET `XmfMp4Editor`.

```c
// From 5 to 8 seconds.
return XmfWebM_CutFile(path, output_path, 5 * second, 8 * second, &real_start) == 0;
```

```rust,no_run
use cadeau::xmf::{webm::WebmError, webm_edit::webm_cut};
use std::time::Duration;

fn cut(path: &str, output_path: &str) -> Result<Duration, WebmError> {
    // From 5 to 8 seconds. The result is where the copy really starts.
    webm_cut(path, output_path, Duration::from_secs(5), Some(Duration::from_secs(8)))
}
```

```csharp
// From 5 to 8 seconds.
ulong realStart = XmfWebMEditor.Cut(path, outputPath, 5 * Second, 8 * Second);
```

## Convert

`XmfConverter` encodes the video again with another codec: for example VP8 in WebM to H.264 in MP4, which more devices can play. The pictures
lose some quality, and a long recording takes minutes, although several threads share it: `SetThreads` limits their number. An encrypted
recording must be decrypted first.

The name of the new file tells its format, unless `SetFormat` chooses it: `.mp4` and `.m4v` give MP4, `.webm` gives WebM, and `.mkv` gives
Matroska. With another name, H.264 goes to MP4, and the other codecs to WebM. `.mp4` works with all the codecs, although fewer players know VP8,
VP9 and AV1 there than H.264. `.webm` works with all but H.264. MP4 files cannot have chapters, subtitles or a second sound, and WebM files
no covers, so ask before it is too late. Their sound is in Opus, which old Apple devices do not play in MP4 files.

`.mkv` makes a Matroska file, which works with all the codecs and keeps everything else: several sounds in any codec, subtitles of any kind,
chapters, tags and attached files. Browsers and phones often do not play it. To keep the video as it is too, see
[Change the container](#change-the-container).

```c
XmfConverter* converter = XmfConverter_Open(path, &error);
if (!converter)
	return false;

XmfConverter_SetCodec(converter, XMF_RECORDER_CODEC_H264);
if (XmfConverter_GetLosses(converter, output_path) & XMF_CONVERTER_LOSS_SOUND)
	puts("The new file will have no sound.");

// The third argument is a function that gets the progress, and can cancel.
success = XmfConverter_Run(converter, output_path, NULL, NULL) == 0;
XmfConverter_Close(converter);
```

```rust,no_run
use cadeau::xmf::{converter::Converter, recorder::RecorderCodec};
use std::ops::ControlFlow;

fn convert(path: &str, output_path: &str) -> Result<(), Box<dyn std::error::Error>> {
    let mut converter = Converter::open(path)?;
    converter.set_codec(RecorderCodec::H264)?;
    if converter.losses(output_path).sound {
        println!("The new file will have no sound.");
    }
    converter.run(output_path, |progress| {
        println!("{:.0} %", progress * 100.0);
        ControlFlow::Continue(()) // Or `Break` to cancel.
    })?;
    Ok(())
}
```

```csharp
using var converter = new XmfConverter(path);
converter.SetCodec(XmfRecorderCodec.H264);
if (converter.GetLosses(outputPath).HasFlag(XmfConverterLosses.Sound))
{
    Console.WriteLine("The new file will have no sound.");
}

// It can also have an IProgress<double> and a CancellationToken.
converter.Run(outputPath);
```

## Hide

`XmfRedactor` makes a copy where areas of the screen are black during a time, for example over a password. Only the parts around this time
are encoded again. The copy is checked before it appears.

```c
XmfRedactor* redactor = XmfRedactor_Open(path, &error);
if (!redactor)
	return false;

XmfRedactArea area = { sizeof(area) };
area.x = 100;
area.y = 200;
area.width = 300;
area.height = 40;
area.start = 5 * second;
area.end = 9 * second;
success = XmfRedactor_AddArea(redactor, &area) == 0 && XmfRedactor_Run(redactor, output_path, NULL, NULL) == 0;
if (success && XmfRedactor_GetRemainingTexts(redactor) > 0)
	puts("Some texts of this time are still there.");
XmfRedactor_Close(redactor);
```

```rust,no_run
use cadeau::xmf::redactor::{RedactArea, Redactor, RedactorError};
use std::ops::ControlFlow;
use std::time::Duration;

fn hide(path: &str, output_path: &str) -> Result<(), RedactorError> {
    let mut redactor = Redactor::open(path)?;
    redactor.add_area(&RedactArea {
        x: 100,
        y: 200,
        width: 300,
        height: 40,
        time: Duration::from_secs(5)..Duration::from_secs(9),
        ..RedactArea::default()
    })?;
    let summary = redactor.run(output_path, |_| ControlFlow::Continue(()))?;
    if summary.remaining_texts > 0 {
        println!("Some texts of this time are still there.");
    }
    Ok(())
}
```

```csharp
using var redactor = new XmfRedactor(path);
redactor.AddArea(new XmfRedactArea { X = 100, Y = 200, Width = 300, Height = 40, Start = 5 * Second, End = 9 * Second });

// It can also have an IProgress<double> and a CancellationToken.
redactor.Run(outputPath);
if (redactor.RemainingTexts > 0)
{
    Console.WriteLine("Some texts of this time are still there.");
}
```

- The original does not change. Delete it if nobody must see it, with the thumbnails, clips and copies made before.
- Texts of this time stay unless you remove them with `XmfRedactor_RemoveTexts`. `XmfRedactor_RemoveTags` removes the title and the tags.
- Transparent pictures are refused, unless you call `XmfRedactor_DropTransparency`. A canvas that a browser recorded is accepted if it is opaque.
- MP4 files with sound in AAC, subtitles, chapters or covers are refused, unless you call `XmfRedactor_DropTracks`. The copy does not have them. It is the
  same for Matroska files with attached files or SRT subtitles.
- The sound stays, unless you make it silent with `XmfRedactor_SilenceSound`. The same content at another time or place on the screen stays.
- During the time of an area, pictures where nothing else changes are left out, since their number would tell the length of a password. Faint
  changes, such as a highlight under the mouse, are only shown with the next picture. A few such pictures can stay, and more with VP8 at the lowest quality.
- An area can also be blurred, or become squares. Do not use this for a secret: a simple program found the right one of 5000 passwords each time.

## Encrypt

A WebM file can be encrypted with AES-128. This makes an encrypted copy of a file, and deletes nothing:

```c
const char* key_id = "recording 1"; // Anyone can read it in the file.
return XmfWebM_ChangeKey(path, output_path, NULL, key, (const uint8_t*) key_id, (uint32_t) strlen(key_id)) == 0;
```

```rust,no_run
use cadeau::xmf::{encryption::{webm_change_key, EncryptionKey}, webm::WebmError};

fn encrypt(path: &str, output_path: &str, key: [u8; 16]) -> Result<(), WebmError> {
    let key = EncryptionKey::new(key, "recording 1"); // Anyone can read this ID in the file.
    webm_change_key(path, output_path, None, Some(&key))
}
```

```csharp
byte[] keyId = Encoding.UTF8.GetBytes("recording 1"); // Anyone can read it in the file.
XmfWebMEncryption.ChangeKey(path, outputPath, oldKey: null, key, keyId);
```

- **Key.** It has 16 random bytes. Use a new one for each recording, and keep it: nothing can read the file without it.
- **Record.** Call `XmfRecorder_SetEncryptionKey` before `XmfRecorder_Init`, and nothing is written in clear.
- **Read.** Call `XmfWebMReader_AddKey` before the first frame. `XmfWebMReader_GetKeyId` tells which key the file needs.
- **Pictures and clips.** `XmfPreview_OpenWithKey` opens an encrypted file. Its clips are encrypted with the same key, but its pictures
  are not.
- **Play in a web page.** See [player.html](../rust/cadeau/examples/encrypt/player.html). Files that the first versions encrypted can
  lose sound or pictures there. `XmfWebM_ChangeKey` repairs them, also with the same key and the same ID.

`XmfWebMEncryption.h` tells what is not hidden, for instance the tags.

### MP4

The MP4 and MOV files of any program can be encrypted too, with the standard that programs and services for videos use. A recorder cannot do it: make
a copy of the finished file.

```c
// XmfMp4Key has the 16 bytes of the ID, then the 16 bytes of the key.
return XmfMp4_ChangeKey(path, output_path, NULL, 0, key, XMF_MP4_SCHEME_CENC) == 0;
```

```rust,no_run
use cadeau::xmf::{encryption::{mp4_change_key, EncryptionKey, Mp4Scheme}, webm::WebmError};

fn encrypt(path: &str, output_path: &str, id: [u8; 16], key: [u8; 16]) -> Result<(), WebmError> {
    let key = EncryptionKey::new(key, id); // The ID of an MP4 file always has 16 bytes.
    mp4_change_key(path, output_path, &[], Some(&key), Mp4Scheme::Cenc)
}
```

```csharp
XmfMp4Encryption.ChangeKey(path, outputPath, oldKeys: null, new XmfMp4Key(id, key), XmfMp4Scheme.Cenc);
```

- **Scheme.** Most programs know `CENC`, such as FFmpeg and browsers. Those of Apple need `CBCS`, which encrypts only a part of the pictures.
- **Decrypt.** Give the old keys, and no new one. `XmfMp4_GetKeyIds` tells which keys a file needs. Nothing tells that a key is wrong: the copy then
  only has noise.
- **Browsers** play an encrypted MP4 file through Media Source, which needs fragments, and not when a `<video>` element only has its address.
  `cadeau remux --fragments` makes such a copy, without the key. The page then gives the key with Clear Key: the `encrypted` event tells its ID.
- **Edit.** The functions of `XmfMp4Edit.h` copy, cut, join and split encrypted files without the key. To change the container, decrypt the file first.

## Sign

A recording can be signed with a private key (Ed25519). Anyone who has the public key can then tell whether somebody changed it:

```c
XmfWebMSignatureInfo info = { .struct_size = sizeof(info) };
int result = XmfWebM_CheckSignature(path, public_key, &info);
return result == 0 && info.has_end;
```

```rust,no_run
use cadeau::xmf::{signature::webm_check_signature, webm::WebmError};

fn is_unchanged(path: &str, public_key: &[u8; 32]) -> Result<bool, WebmError> {
    match webm_check_signature(path, public_key) {
        Ok(signature) => Ok(signature.has_end),
        Err(WebmError::Signature) => Ok(false),
        Err(error) => Err(error), // For example, there is no such file.
    }
}
```

```csharp
XmfWebMSignature signature = XmfWebMSignature.Check(path, publicKey); // Throws an exception if the file was changed.
return signature.HasEnd;
```

- **Record.** Call `XmfRecorder_SetSigningKey` before `XmfRecorder_Init`. There is a signature every 10 seconds, and one at the end.
- **Keys.** The private key has 32 random bytes. `XmfWebM_GetPublicKey` gives the public one. Whoever has the private key can sign
  anything, so keep it where only the recorder can read it.
- **Missing end.** After a crash, the file has no last signature, and is only proven up to `info.time`. It looks the same when
  somebody removed the end.
- **What is proven.** The one who recorded had the key, and nothing changed since. This does not prove when it was recorded.
- **Copies.** A repaired file keeps its signatures. All the other copies lose them, so keep the original file.
- **Encryption.** A file can be signed and encrypted. Checking it does not need the key of the encryption.

`XmfWebMSignature.h` has the details. MP4 files cannot be signed.

## Save pictures with transparency

`XmfVpxEncoder` encodes the pictures of a program with VP8 or VP9, and `XmfWebMWriter` saves them. The fourth byte of the pixels is
then the alpha: 0 where the picture is transparent, and 255 where it is opaque.

```c
XmfVpxEncoderConfig config = {
	.codec = VP9, .width = WIDTH, .height = HEIGHT, .bitrate = 2000, // In kbit/s.
	.timebase_num = 1, .timebase_den = 1000, .threads = 1, .preset = XMF_VPX_PRESET_SANE
};
XmfVpxEncoderQuantizerRange options = {
	.struct_size = sizeof(options), .min_quantizer = XMF_VPX_UNSET, .max_quantizer = XMF_VPX_UNSET,
	.image_format = XMF_VPX_UNSET, .transparency = XMF_VPX_TRANSPARENT, .alpha_quantizer = XMF_VPX_UNSET
};
XmfVpxEncoder* encoder = XmfVpxEncoder_CreateEx(config, &options);
if (!encoder)
	return false;

XmfWebMTrackInfo track = {
	.struct_size = sizeof(track), .type = XMF_WEBM_VIDEO, .codec = XMF_WEBM_CODEC_VP9, .width = WIDTH, .height = HEIGHT,
	.color_primaries = 1, .color_transfer = 13, .color_matrix = 1, .color_range = 2, // Those of XmfVpxEncoder_EncodeBgra.
	.flags = XMF_WEBM_TRACK_TRANSPARENT
};
XmfWebMWriter* writer = XmfWebMWriter_New();
XmfWebMWriter_SetFileName(writer, path);
bool success = XmfWebMWriter_AddTrack(writer, &track) == 1;

for (int i = 0; success && i < 50; i++)
{
	draw_transparent(pixels, i);
	success = XmfVpxEncoder_EncodeBgra(encoder, pixels, STEP, i * 40, 40, 0) == 0;

	vpx_codec_iter_t position = NULL;
	XmfVpxPacket* packet = XmfVpxEncoder_GetPacket(encoder, &position);
	if (!packet)
		continue; // The encoder dropped the picture, to stay under the bitrate.

	XmfVpxFrame* encoded = XmfVpxPacket_GetFrame(packet);
	XmfWebMFrame frame = { .struct_size = sizeof(frame), .track = 1, .time = i * 40000000ull };
	frame.flags = XmfVpxFrame_GetFlags(encoded) & VPX_FRAME_IS_KEY ? XMF_WEBM_KEY_FRAME : 0;
	XmfVpxFrame_GetBuffer(encoded, &frame.data, &frame.size);
	XmfVpxFrame_GetAlpha(encoded, &frame.alpha, &frame.alpha_size);
	success = success && XmfWebMWriter_WriteFrame(writer, &frame) == 0;

	XmfVpxEncoder_FreeEncodedFrame((uint8_t*) frame.data);
	XmfVpxEncoder_FreeEncodedFrame((uint8_t*) frame.alpha);
	XmfVpxFrame_Destroy(encoded);
	XmfVpxPacket_Destroy(packet);
}

success = XmfWebMWriter_Finish(writer) == 0 && success;
XmfWebMWriter_Free(writer);
XmfVpxEncoder_Destroy(encoder);
```

```rust,no_run
use cadeau::xmf::vpx::{VpxCodec, VpxEncoder, VpxEncoderPreset, VpxTransparency};
use cadeau::xmf::webm::{WebmCodec, WebmColors, WebmFrame, WebmTrack, WebmWriter};
use std::error::Error;
use std::time::Duration;

fn save_transparent(path: &str, pictures: &[Vec<u8>]) -> Result<(), Box<dyn Error>> {
    let (width, height) = (640, 360);
    let mut encoder = VpxEncoder::builder()
        .codec(VpxCodec::VP9)
        .width(width)
        .height(height)
        .bitrate(2000) // In kbit/s.
        .timebase_num(1)
        .timebase_den(1000)
        .threads(1)
        .preset(VpxEncoderPreset::Sane)
        .transparency(VpxTransparency::KeepColors)
        .build()?;
    let mut writer = WebmWriter::to_file(path)?;
    let track = WebmTrack::video(WebmCodec::Vp9, width, height)
        .with_colors(WebmColors::RECORDER)
        .with_transparency();
    let track = writer.add_track(&track)?;

    for (time, picture) in (0u32..).step_by(40).zip(pictures) {
        encoder.encode_bgra(picture, 640 * 4, time.into(), 40, 0)?;
        // There is no packet if the encoder dropped the picture, to stay under the bitrate.
        for frame in encoder.packet_iterator().filter_map(|packet| packet.frame()) {
            let (data, alpha) = (frame.buffer().ok_or("no data")?, frame.alpha());
            let time = Duration::from_millis(time.into());
            writer.write_frame(
                &WebmFrame::new(track, time, &data)
                    .with_alpha(alpha.as_deref())
                    .with_keyframe(frame.is_key_frame()),
            )?;
        }
    }
    writer.finish()?;
    Ok(())
}
```

```csharp
var config = new XmfVpxEncoderConfig
{
    Codec = XmfVpxCodec.VP9,
    Width = Width,
    Height = Height,
    Bitrate = 2000, // In kbit/s.
    TimebaseNumerator = 1,
    TimebaseDenominator = 1000,
    Threads = 1,
    Preset = XmfVpxEncoderPreset.Sane,
};
using var encoder = new XmfVpxEncoder(config, new XmfVpxEncoderOptions { Transparency = XmfVpxTransparency.Transparent });
using var writer = new XmfWebMWriter(path);
uint track = writer.AddTrack(new XmfWebMTrack
{
    Type = XmfWebMTrackType.Video,
    Codec = XmfWebMCodec.VP9,
    Width = Width,
    Height = Height,
    Colors = XmfWebMColors.Recorder,
    IsTransparent = true,
});

for (int i = 0; i < 50; i++)
{
    DrawTransparent(i);
    XmfVpxEncodedFrame frame = encoder.Encode(picture, Step, i * 40, 40);
    if (frame != null) // Otherwise the encoder dropped the picture, to stay under the bitrate.
    {
        writer.WriteFrame(track, frame, (ulong)i * 40_000_000);
    }
}

writer.Finish();
```

- **Colors.** They must not be multiplied by the alpha: a half-transparent red pixel is `0, 0, 255, 128`.
- **Hidden colors.** Those where the alpha is 0 are encoded too. If they are not simple, `XMF_VPX_TRANSPARENT_FLAT` makes the file smaller.
- **Players.** Chrome, Edge and Firefox show the video over the page. Safari usually shows it as opaque, with the hidden colors: give
  these a color that suits the page.
- **Reading.** `XmfVideoDecoder` gives the alpha back: see [Decode](#decode).

## Remote desktop

`XmfH264Encoder` makes H.264 packets of the changes of a screen, and `XmfH264Joiner` draws their areas. How they travel is up to your
application: it sends the kind of picture, the data and the areas of each packet.

The encoder compares each image with the one before.

```c
XmfH264EncoderConfig config = { sizeof(config), WIDTH, HEIGHT, XMF_H264_444_V2 };
config.bitrate = 10000000; // What the connection can carry, in bits per second. 0 if there is no limit.
XmfH264Encoder* encoder = XmfH264Encoder_New(&config);

for (int i = 0; encoder && i < 130; i++)
{
	XmfArea changed = { 0, 100, WIDTH, 100 }; // It can be larger than what really changed.
	XmfH264FrameOptions options = { sizeof(options), 0, &changed, 1 };
	if (i < 100)
		draw(pixels, i);
	else if (XmfH264Encoder_IsComplete(encoder))
		break;
	else
		options.changed_count = 0; // Nothing changes now, but what did not fit in the bitrate is still missing.

	XmfH264Encoder_EncodeBgra(encoder, pixels, STEP, i * 33 * millisecond, &options);
	XmfH264Packet packet = { sizeof(packet) };
	while (XmfH264Encoder_NextPacket(encoder, &packet) > 0)
		send_packet(packet.picture, packet.data, packet.size, packet.areas, packet.area_count);
}

XmfH264Encoder_Free(encoder);
```

The client has a decoder and a joiner:

```c
decoder = XmfVideoDecoder_New(XMF_WEBM_CODEC_H264, 1);
XmfVideoDecoder_SetLowDelay(decoder, 1); // Each packet gives its picture at once.
joiner = XmfH264Joiner_New(XMF_H264_444_V2, XMF_H264_MAIN_CHROMA_DETECT);
```

It gives them each packet, in the order of the encoder:

```c
XmfVideoFrame frame = { sizeof(frame) };
if (XmfVideoDecoder_Decode(decoder, data, size, 0) < 0 || XmfVideoDecoder_NextFrame(decoder, &frame) <= 0)
	return false; // Ask for a key frame.

XmfH264Joiner_TakePicture(joiner, picture, decoder);
return XmfH264Joiner_ToBgra(joiner, picture, screen, WIDTH, HEIGHT, STEP, areas, area_count) == 0;
```

In Rust, with both sides:

```rust,no_run
use cadeau::xmf::decoder::{Area, VideoDecoder};
use cadeau::xmf::h264::{H264Colors, H264Encoder, H264EncoderConfig, H264FrameOptions, H264Joiner, H264Packet, H264Picture};
use std::time::Duration;

fn share(pixels: &mut [u8], send: impl Fn(H264Packet)) -> Result<(), Box<dyn std::error::Error>> {
    let mut config = H264EncoderConfig::new(640, 360);
    config.colors = H264Colors::Yuv444V2;
    config.bitrate = Some(10_000_000); // What the connection can carry, in bits per second. `None` if there is no limit.
    let mut encoder = H264Encoder::new(&config)?;

    for i in 0..130 {
        let everything = [Area { x: 0, y: 0, width: 640, height: 360 }];
        let mut changed = &everything[..]; // It can be larger than what really changed.
        if i < 100 {
            pixels.fill(i); // Draw the image here.
        } else if encoder.is_complete() {
            break;
        } else {
            changed = &[]; // Nothing changes now, but what did not fit in the bitrate is still missing.
        }

        let options = H264FrameOptions { changed: Some(changed), ..H264FrameOptions::default() };
        encoder.encode_bgra(pixels, 640 * 4, Duration::from_millis(33) * i.into(), options)?;
        while let Some(packet) = encoder.next_packet()? {
            send(packet);
        }
    }
    Ok(())
}

// For the decoder, call `set_low_delay(true)` first: each packet then gives its picture at once.
fn receive(
    (decoder, joiner): (&mut VideoDecoder, &mut H264Joiner),
    (picture, data, areas): (H264Picture, &[u8], &[Area]),
    screen: &mut [u8],
) -> Result<(), Box<dyn std::error::Error>> {
    decoder.decode(data, Duration::ZERO)?; // After an error, ask for a key frame.
    if let Some(frame) = decoder.next_frame()? {
        joiner.take_picture(picture, &frame)?;
        joiner.write_bgra(picture, screen, 640, 360, 640 * 4, areas)?;
    }
    Ok(())
}
```

In C#:

```csharp
var config = new XmfH264EncoderConfig { Width = Width, Height = Height, Colors = XmfH264Colors.Yuv444V2 };
config.Bitrate = 10_000_000; // What the connection can carry, in bits per second. 0 if there is no limit.
using var encoder = new XmfH264Encoder(config);

for (int i = 0; i < 100 || (i < 130 && !encoder.IsComplete); i++)
{
    var options = new XmfH264FrameOptions { Changed = Array.Empty<XmfArea>() };
    if (i < 100)
    {
        Draw(i);
        options.Changed = new[] { new XmfArea(0, 100, Width, 100) }; // It can be larger than what really changed.
    }

    // From 100, nothing changes, but what did not fit in the bitrate is still missing.
    encoder.Encode(pixels, Step, (ulong)i * 33 * Millisecond, options);
    while (encoder.TryGetPacket(out XmfH264Packet packet))
    {
        Send(packet.Picture, packet.Data, packet.Areas);
    }
}
```

```csharp
using var decoder = new XmfVideoDecoder(XmfVideoCodec.H264);
decoder.SetLowDelay(true); // Each packet gives its picture at once.
using var joiner = new XmfH264Joiner(XmfH264Colors.Yuv444V2);
```

```csharp
decoder.Decode(data, 0); // After an exception, ask for a key frame.
if (decoder.TryGetFrame(out _))
{
    joiner.TakePicture(picture, decoder);
    joiner.ToBgra(picture, screen, Width, Height, Step, areas);
}
```

These settings are a good start for 1920x1080:

| Connection | `colors` | `bitrate` | `late_colors` |
| --- | --- | --- | --- |
| Always under about 5 Mbit/s | `XMF_H264_420` | What it can carry | |
| From about 5 Mbit/s | `XMF_H264_444_V2` | What it can carry | 1 if the computer is slow, or much moves |
| A fast local network | `XMF_H264_444_V2` | 0 | 0, or 1 as above |

- **Colors.** `XMF_H264_420` blurs colored text, but it takes the least time and bits. The two others have all the colors, in two pictures, for
  decoders that only support 4:2:0. `XMF_H264_444` is for clients that do not know `XMF_H264_444_V2`. On a slow connection, the colors would take
  bits from the text that moves.
- **When the image stops.** What did not fit in the bitrate, or has a low quality, is better after each new packet. So while
  `XmfH264Encoder_IsComplete` returns 0, encode the same image about 30 times per second, with no changed area. Some calls give no packet, for
  example when the bitrate has no room yet. When it returns 1, wait for the next change.
- **A slow connection.** The client must get all the packets. When they wait in your application, do not drop any: encode fewer images. Call
  `XmfH264Encoder_SetRate` when the speed of the connection changes.
- **A connection that is slow for some time.** Keep 4:4:4, and call `XmfH264Encoder_SetSecondPicture` with `XMF_H264_SECOND_NEVER`. New parts of the
  image are then as with 4:2:0, in the same stream and without a key frame. Call it again with `XMF_H264_SECOND_AT_ONCE` when the connection is
  fast again, and the colors come back. For 1920x1080, stop the colors under about 4 Mbit/s and start them again above 6, so that they do not
  change all the time.
- **Time.** An image where everything changes takes much longer than a small change. With 4:4:4, set `late_colors` so that what moves takes about as
  long as with 4:2:0, and `threads` for large screens. `XmfH264Joiner_SetThreads` does the same for the client. Both use one thread unless you ask
  for more.
- **A new client, or a lost packet.** Set `XMF_H264_KEY_FRAME` for the next image. An image with another size needs a new encoder, decoder and joiner.
- **Other decoders.** The decoder of a graphics card also works: give its pictures to `XmfH264Joiner_SetPicture`, with all their blocks for 4:4:4. To
  use another encoder, see `XmfH264MainChroma`.

## Matroska files

WebM is the part of Matroska that browsers play. This copies a Matroska file (`.mkv`) to a WebM one, without encoding it again:

```c
uint32_t left_out;
return XmfWebM_ConvertContainer(path, output_path, XMF_WEBM_CONTAINER_WEBM, 0, &left_out) == 0;
```

```rust,no_run
use cadeau::xmf::webm_edit::{webm_from_matroska, WebmConvertError, WebmUnsupportedTracks};

fn convert(path: &str, output_path: &str) -> Result<usize, WebmConvertError> {
    webm_from_matroska(path, output_path, WebmUnsupportedTracks::Refuse)
}
```

```csharp
int leftOut = XmfWebMEditor.ConvertFromMatroska(path, outputPath);
```

- **Video and sound.** They must be in VP8, VP9, AV1, Opus or Vorbis. With another codec, such as H.264, this fails with
  `XMF_WEBM_ERROR_TRACK` and does not touch the output. `XMF_WEBM_CONVERT_LEAVE_OUT_TRACKS` copies the other tracks instead.
- **Subtitles.** SRT and WebVTT ones are kept, without their colors. The other ones are left out.
- **Result.** It is the number of tracks that were left out. Attached files are lost too, but are not counted.

The command line tool also copies a Matroska file to another one, with all that it has: subtitles of any kind, attached files such as
fonts and covers, and all the lists of chapters. The name of the output tells it:

```sh
cadeau cut film.mkv --start 10:00 --end 12:00 -o part.mkv
```

The functions that cut, join, split, shorten and repair do the same in C, Rust and .NET. `XmfWebMMuxer_RemuxEx` has the flag
`XMF_WEBM_REMUX_KEEP_MATROSKA` for it. With another name, the copy is a WebM file, and `XmfWebM_GetLosses` tells before what it will not have.

The title, tags, chapters and attached files of a WebM or Matroska file can change without a copy, in the same short time for any size:

```sh
cadeau edit film.mkv --title "A film" --tag ARTIST=Someone --chapter 0=Start --chapter 10:00=End --attach cover.jpg
```

`XmfWebMChanges_Apply` does this in C. It is `WebmChanges` in `cadeau`, and `XmfWebMChanges` in .NET.

One track, or an attached file, can be saved alone:

```sh
cadeau extract film.mkv --track 1 -o film.h264
cadeau extract film.mkv --attached cover.jpg -o cover.jpg
```

`XmfWebM_ExtractTrack` saves a track in C, Rust and .NET, and `XmfWebM_GetTrackExtension` tells in which kind of file.

`XmfWebMReader` reads `.mkv` files directly, also with H.264, SRT and attached files.

## Change the container

An MP4 file can become a Matroska or WebM one, and a Matroska or WebM file an MP4 one, without encoding them again:

```c
uint32_t left_out;
return XmfMp4_ConvertContainer(path, output_path, XMF_MP4_CONTAINER_MATROSKA, 0, &left_out) == 0;
```

```rust,no_run
use cadeau::xmf::mp4_edit::{convert_container, VideoContainer};
use cadeau::xmf::webm_edit::{WebmConvertError, WebmUnsupportedTracks};

fn to_matroska(path: &str, output_path: &str) -> Result<usize, WebmConvertError> {
    convert_container(path, output_path, VideoContainer::Matroska, WebmUnsupportedTracks::Refuse)
}
```

```csharp
int leftOut = XmfMp4Editor.ConvertContainer(path, outputPath, XmfMp4Container.Matroska);
```

The command line tool does it when the name of the output asks for it:

```sh
cadeau remux film.mkv -o film.mp4
```

- **Video and sound.** MP4 and Matroska files can have most codecs, including H.264, HEVC and AAC. A track that the output cannot have is an error, as
  for the copy to WebM above, and `XMF_MP4_CONVERT_LEAVE_OUT_TRACKS` copies the others instead. In a Matroska file, a codec without a name there,
  such as DNxHD, keeps its description from the MP4 file. FFmpeg and MKVToolNix know this, but few players do.
- **Subtitles.** SRT ones become the timed text of MP4, and the other way around. They keep bold, italic and underlined text. WebVTT ones are kept.
  The other ones are left out.
- **What is kept.** Languages, names, chapters, tags, rotation, colors, subtitles that players must show, 3D videos with the picture for the left eye first,
  and the events of a recording. The covers of an MP4 file become
  pictures that are attached to the Matroska file, and the other way around. Other attached files are left out. Chapters that are inside others come after
  them in an MP4 file.
- **Times.** Those of Matroska files are in milliseconds. For a usual frame rate, the MP4 file gets the exact ones.

## Change the tags of an MP4 file

`XmfMp4Metadata` has the tags, the chapters and the covers of an MP4 or QuickTime file from any program. Read those of a file, change them, then copy
the file with them. Nothing is encoded again:

```c
int error = 0;
XmfMp4Metadata* metadata = XmfMp4Metadata_Read(path, &error);
if (!metadata)
	return false;

bool success = XmfMp4Metadata_SetTag(metadata, "TITLE", "Demo") == 0
	&& XmfMp4Metadata_AddChapter(metadata, 0, "Start") == 0
	&& XmfMp4Metadata_Write(metadata, path, tagged_path) == 0;
XmfMp4Metadata_Free(metadata);
return success;
```

```rust,no_run
use cadeau::xmf::mp4_metadata::{Mp4Chapter, Mp4Metadata};
use cadeau::xmf::webm::WebmError;
use std::time::Duration;

fn add_title(path: &str, tagged_path: &str) -> Result<(), WebmError> {
    let mut metadata = Mp4Metadata::read(path)?;
    metadata.tags.retain(|(name, _)| name != "TITLE");
    metadata.tags.push(("TITLE".to_owned(), "Demo".to_owned()));
    metadata.chapters.push(Mp4Chapter {
        start: Duration::ZERO,
        title: "Start".to_owned(),
    });
    metadata.write(path, tagged_path)
}
```

```csharp
XmfMp4Metadata metadata = XmfMp4Metadata.Read(path);
metadata.SetTag("TITLE", "Demo");
metadata.Chapters.Add(new XmfMp4Chapter(0, "Start"));
metadata.Write(path, taggedPath);
```

```sh
cadeau tag film.mp4 -o tagged.mp4 --set TITLE=Demo --chapter 0=Start --cover cover.png
```

- **Tags.** Names can be anything. Most programs know `TITLE`, `ARTIST`, `ALBUM`, `GENRE`, `DATE` and `COMMENT`, among others.
- **Covers.** They are pictures in JPEG, PNG or BMP. Most programs only show the first one.
- **Encryption.** An encrypted file does not need its key, and stays encrypted, but anyone can read its tags, chapters and covers.

## Send over the web in small files

HLS and DASH players load a video in small files, and only those that they play. `XmfMp4_WriteSegments` makes them from an MP4, Matroska or WebM
file, without encoding it again. Any web server can send them:

```c
return XmfMp4_WriteSegments(path, folder_path, 0, 0, &left_out) == 0;
```

```rust,no_run
use cadeau::xmf::mp4_edit::write_segments;
use cadeau::xmf::webm_edit::{WebmConvertError, WebmUnsupportedTracks};

fn to_segments(path: &str, folder_path: &str) -> Result<usize, WebmConvertError> {
    write_segments(path, folder_path, None, WebmUnsupportedTracks::Refuse)
}
```

```csharp
int leftOut = XmfMp4Editor.WriteSegments(path, folderPath);
```

```sh
cadeau segment film.mp4 -o film
```

- **Players.** Give them the address of `main.m3u8` for HLS, or of `manifest.mpd` for DASH. Safari and recent versions of Chromium play the first one in a
  `<video>` element. Other browsers need a library such as hls.js, dash.js or Shaka Player.
- **Duration.** Each file has at least 4 seconds, or what you ask for, and starts at a key frame of the video. A recording with few key frames has long
  files: use encoders with a key frame every few seconds for such a use.
- **Sound and subtitles.** Each track has its own files, so that a player only loads one language. Subtitles become a WebVTT file. Chapters, tags and
  covers are not in the lists.
- **Encryption.** An encrypted MP4 file stays so, without its subtitles. It only has the list for DASH, since HLS needs the address of the key.

## Repair

A recording that was cut short, for example by a crash, still plays, but has no index and no duration. `XmfWebM_RepairFile` and
`XmfMp4_Remux` make a copy that has them. `XmfMp4_Remux` also accepts the MP4 files of other programs, and copies all their tracks. `XmfWebM_CheckFile` tells what is wrong with a WebM file.
