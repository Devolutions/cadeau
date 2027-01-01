using System;
using System.Runtime.InteropServices;
using System.Text;
using Devolutions.Cadeau;

// The examples of docs/guide.md in C#. The program makes a recording in the current folder, then uses it.

const int Width = 640;
const int Height = 360;
const int Step = Width * 4;

byte[] pixels = new byte[Step * Height];
GCHandle pin = GCHandle.Alloc(pixels, GCHandleType.Pinned);
IntPtr picture = pin.AddrOfPinnedObject();

Record("guide.webm");
RecordLive();
int count = Decode("guide.webm");
SaveThumbnail("guide.webm", "guide.png");
Cut("guide.webm", "guide-cut.webm");
Convert("guide.webm", "guide.mp4");
ConvertContainer("guide.mp4", "guide.mkv");
WriteSegments("guide.mp4", "guide-segments");
ChangeTags("guide.mp4", "guide-tagged.mp4");
Hide("guide.webm", "guide-hidden.webm");
SaveTransparent("guide-transparent.webm");
int transparentCount = Decode("guide-transparent.webm");
Encrypt("guide.webm", "guide-encrypted.webm", new byte[XmfWebMEncryption.KeySize]); // A real key is random.
EncryptMp4("guide.mp4", "guide-encrypted.mp4", new byte[16], new byte[16]); // Both are random.
ConvertFile("guide.webm", "guide-converted.webm"); // A WebM file is also a Matroska file.
byte[] signingKey = new byte[XmfWebMSignature.KeySize]; // A real key is random too.
RecordSigned("guide-signed.webm", signingKey);
bool isShared = ShareScreen();
bool isUnchanged = IsUnchanged("guide-signed.webm", XmfWebMSignature.GetPublicKey(signingKey));

pin.Free();
bool success = count == 100 && transparentCount > 0 && isShared && isUnchanged;
Console.WriteLine(success ? "success" : "failure");
return success ? 0 : 1;

// Draws a square that moves. A pixel is blue, green, red and one byte that is not used.
void Draw(int index)
{
    Array.Fill(pixels, (byte)40);
    for (int y = 100; y < 200; y++)
    {
        Array.Fill(pixels, (byte)200, y * Step + index * 8 % (Width - 100) * 4, 100 * 4);
    }
}

// Same as Draw, but the background is transparent. The last byte of a pixel is the alpha.
void DrawTransparent(int index)
{
    Draw(index);
    for (int i = 0; i < pixels.Length; i += 4)
    {
        pixels[i + 3] = pixels[i] == 40 ? (byte)0 : (byte)255;
    }
}

void SaveTransparent(string path)
{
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
}

void Record(string path)
{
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
}

void SendToViewers(byte[] data) => Console.WriteLine($"live: {data.Length} bytes");

void Forward(XmfBipBuffer buffer, XmfLiveStream stream)
{
    byte[] data = new byte[(int)buffer.GetUsedSize()];
    GCHandle pin = GCHandle.Alloc(data, GCHandleType.Pinned);
    buffer.Read(pin.AddrOfPinnedObject(), (nuint)data.Length);
    pin.Free();

    stream.Write(data);
    SendToViewers(data);
}

void RecordLive()
{
    using var buffer = new XmfBipBuffer();
    using var stream = new XmfLiveStream();
    using var recorder = new XmfRecorder();
    recorder.SetBipBuffer(buffer); // Instead of SetFileName.
    recorder.SetFrameSize(Width, Height);
    recorder.SetFrameRate(10);
    recorder.SetKeyFrameInterval(2000);
    recorder.SetCurrentTime(1);
    recorder.Init();

    for (int i = 0; i < 100; i++)
    {
        Draw(i);
        recorder.SetCurrentTime((ulong)(1 + i * 100));
        recorder.UpdateFrame(picture, 0, 0, Width, Height, Step);
        Forward(buffer, stream);
    }

    // What a viewer who comes now must receive first. It is null before the first key frame.
    byte[] start = stream.GetStart(out ulong time);
    SendToViewers(start);

    recorder.Uninit();
    Forward(buffer, stream); // The end of the stream.
}

int Decode(string path)
{
    const int Video = 1; // Recordings have the video in their first track.
    int count = 0;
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

    return count;
}

void SaveThumbnail(string path, string imagePath)
{
    using var preview = new XmfPreview(path);
    preview.GetFirstPicture(320, 180).SaveFile(imagePath);
}

void Cut(string path, string outputPath)
{
    const ulong Second = 1_000_000_000;

    // From 5 to 8 seconds.
    ulong realStart = XmfWebMEditor.Cut(path, outputPath, 5 * Second, 8 * Second);
}

void Convert(string path, string outputPath)
{
    using var converter = new XmfConverter(path);
    converter.SetCodec(XmfRecorderCodec.H264);
    if (converter.GetLosses(outputPath).HasFlag(XmfConverterLosses.Sound))
    {
        Console.WriteLine("The new file will have no sound.");
    }

    // It can also have an IProgress<double> and a CancellationToken.
    converter.Run(outputPath);
}

void Hide(string path, string outputPath)
{
    const ulong Second = 1_000_000_000;

    using var redactor = new XmfRedactor(path);
    redactor.AddArea(new XmfRedactArea { X = 100, Y = 200, Width = 300, Height = 40, Start = 5 * Second, End = 9 * Second });

    // It can also have an IProgress<double> and a CancellationToken.
    redactor.Run(outputPath);
    if (redactor.RemainingTexts > 0)
    {
        Console.WriteLine("Some texts of this time are still there.");
    }
}

// Shows the pixels in another place, and compares what the client has in the end.
bool ShareScreen()
{
    const ulong Millisecond = 1_000_000;
    byte[] screen = new byte[pixels.Length];

    using var decoder = new XmfVideoDecoder(XmfVideoCodec.H264);
    decoder.SetLowDelay(true); // Each packet gives its picture at once.
    using var joiner = new XmfH264Joiner(XmfH264Colors.Yuv444V2);

    void Receive(XmfH264Picture picture, byte[] data, XmfArea[] areas)
    {
        decoder.Decode(data, 0); // After an exception, ask for a key frame.
        if (decoder.TryGetFrame(out _))
        {
            joiner.TakePicture(picture, decoder);
            joiner.ToBgra(picture, screen, Width, Height, Step, areas);
        }
    }

    // A real program sends the packet and its areas to the client through the network.
    void Send(XmfH264Picture picture, byte[] data, XmfArea[] areas) => Receive(picture, data, areas);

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

    for (int i = 0; i < pixels.Length; i++)
    {
        if (i % 4 != 3 && Math.Abs(screen[i] - pixels[i]) > 24)
        {
            return false;
        }
    }

    return true;
}

void Encrypt(string path, string outputPath, byte[] key)
{
    byte[] keyId = Encoding.UTF8.GetBytes("recording 1"); // Anyone can read it in the file.
    XmfWebMEncryption.ChangeKey(path, outputPath, oldKey: null, key, keyId);
}

void EncryptMp4(string path, string outputPath, byte[] id, byte[] key)
{
    XmfMp4Encryption.ChangeKey(path, outputPath, oldKeys: null, new XmfMp4Key(id, key), XmfMp4Scheme.Cenc);
}

// Records one second with a signature.
void RecordSigned(string path, byte[] key)
{
    using var recorder = new XmfRecorder();
    recorder.SetFileName(path);
    recorder.SetFrameSize(Width, Height);
    recorder.SetFrameRate(10);
    recorder.SetCurrentTime(1);

    if (!recorder.SetSigningKey(key) || !recorder.Init())
    {
        throw new InvalidOperationException("The recording cannot start.");
    }

    for (int i = 0; i < 10; i++)
    {
        Draw(i);
        recorder.SetCurrentTime((ulong)(1 + i * 100));
        recorder.UpdateFrame(picture, 0, 0, Width, Height, Step);
    }

    recorder.Uninit();
}

bool IsUnchanged(string path, byte[] publicKey)
{
    XmfWebMSignature signature = XmfWebMSignature.Check(path, publicKey); // Throws an exception if the file was changed.
    return signature.HasEnd;
}

void ConvertContainer(string path, string outputPath)
{
    int leftOut = XmfMp4Editor.ConvertContainer(path, outputPath, XmfMp4Container.Matroska);
}

void ChangeTags(string path, string taggedPath)
{
    XmfMp4Metadata metadata = XmfMp4Metadata.Read(path);
    metadata.SetTag("TITLE", "Demo");
    metadata.Chapters.Add(new XmfMp4Chapter(0, "Start"));
    metadata.Write(path, taggedPath);
}

void WriteSegments(string path, string folderPath)
{
    int leftOut = XmfMp4Editor.WriteSegments(path, folderPath);
}

void ConvertFile(string path, string outputPath)
{
    int leftOut = XmfWebMEditor.ConvertFromMatroska(path, outputPath);
}
