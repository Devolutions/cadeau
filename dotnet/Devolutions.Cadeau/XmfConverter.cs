using Microsoft.Win32.SafeHandles;
using System;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

namespace Devolutions.Cadeau
{
    /// <summary>Format of a new file of <see cref="XmfConverter"/>.</summary>
    public enum XmfConverterFormat : uint
    {
        /// <summary>
        /// The name of the new file tells it: MP4 for ".mp4" and ".m4v", WebM for ".webm", and Matroska for ".mkv". With another name,
        /// it is MP4 for H.264, and WebM for the other codecs.
        /// </summary>
        Auto = 0,

        /// <summary>WebM cannot have H.264.</summary>
        WebM = 1,

        /// <summary>Fewer players know VP8, VP9 and AV1 in MP4 than H.264.</summary>
        Mp4 = 2,

        /// <summary>
        /// It can have all the codecs, and keeps everything that the recording has: several sounds in any codec, all kinds of texts,
        /// chapters, tags and attached files. Browsers and the players of phones often do not play it.
        /// </summary>
        Matroska = 3,
    }

    /// <summary>What a new file of <see cref="XmfConverter"/> cannot have.</summary>
    [Flags]
    public enum XmfConverterLosses : uint
    {
        None = 0,

        Sound = 1,

        /// <summary>Events, subtitles and other texts.</summary>
        Text = 2,

        Chapters = 4,

        Tags = 8,

        /// <summary>All the video tracks except the first one.</summary>
        OtherVideo = 16,

        Transparency = 32,

        /// <summary>
        /// A part of the colors: the new video has 8 bits, and only VP9 can have the color of each pixel (4:4:4).
        /// </summary>
        Colors = 64,

        /// <summary>
        /// The files that are attached to a Matroska file, or the covers of an MP4 file. Another Matroska file keeps them all. An MP4
        /// file keeps those that are pictures (JPEG, PNG or BMP), as covers, up to 16 MiB.
        /// </summary>
        Attachments = 128,
    }

    /// <summary>
    /// Encodes the video of a recording again with another codec, and copies the rest: for example VP8 in WebM to H.264 in MP4, or
    /// to AV1 in WebM, MP4 or Matroska. A converter can be used from any thread, but only by one at a time.
    /// </summary>
    /// <remarks>
    /// It reads a WebM or Matroska file, or an MP4 file, with VP8, VP9, AV1 or H.264. Each picture loses some quality, as with any encoder. All the
    /// pictures are kept, with their times.
    /// </remarks>
    public sealed class XmfConverter : IDisposable
    {
        private readonly ConverterHandle handle;

        private sealed class ConverterHandle : SafeHandleZeroOrMinusOneIsInvalid
        {
            private ConverterHandle() : base(ownsHandle: true) { }

            protected override bool ReleaseHandle()
            {
                Ffi.Close(this.handle);
                return true;
            }
        }

        private static class Ffi
        {
            private const string Lib = "xmf";

            [DllImport(Lib, EntryPoint = "XmfConverter_Open")]
            public static extern ConverterHandle Open(byte[] inputPath, out int error);

            [DllImport(Lib, EntryPoint = "XmfConverter_Close")]
            public static extern void Close(IntPtr converter);

            [DllImport(Lib, EntryPoint = "XmfConverter_SetCodec")]
            [return: MarshalAs(UnmanagedType.U1)]
            public static extern bool SetCodec(ConverterHandle converter, uint codec);

            [DllImport(Lib, EntryPoint = "XmfConverter_SetFormat")]
            [return: MarshalAs(UnmanagedType.U1)]
            public static extern bool SetFormat(ConverterHandle converter, uint format);

            [DllImport(Lib, EntryPoint = "XmfConverter_SetQuality")]
            [return: MarshalAs(UnmanagedType.U1)]
            public static extern bool SetQuality(ConverterHandle converter, uint quality);

            [DllImport(Lib, EntryPoint = "XmfConverter_SetFrameRate")]
            [return: MarshalAs(UnmanagedType.U1)]
            public static extern bool SetFrameRate(ConverterHandle converter, uint frameRate);

            [DllImport(Lib, EntryPoint = "XmfConverter_SetKeyFrameInterval")]
            [return: MarshalAs(UnmanagedType.U1)]
            public static extern bool SetKeyFrameInterval(ConverterHandle converter, uint interval);

            [DllImport(Lib, EntryPoint = "XmfConverter_SetThreads")]
            [return: MarshalAs(UnmanagedType.U1)]
            public static extern bool SetThreads(ConverterHandle converter, uint threads);

            [DllImport(Lib, EntryPoint = "XmfConverter_GetLosses")]
            public static extern uint GetLosses(ConverterHandle converter, byte[] outputPath);

            [DllImport(Lib, EntryPoint = "XmfConverter_Run")]
            public static extern int Run(ConverterHandle converter, byte[] outputPath, XmfProgress.Function progress, IntPtr context);

            [DllImport(Lib, EntryPoint = "XmfConverter_GetLostPictures")]
            public static extern ulong GetLostPictures(ConverterHandle converter);
        }

        /// <summary>Opens a WebM, Matroska or MP4 file. Its content tells which one it is, and not its name.</summary>
        /// <exception cref="XmfWebMException">The file cannot be read, has no video, or is encrypted.</exception>
        /// <exception cref="XmfDecodeException">There is no decoder for the video.</exception>
        public XmfConverter(string inputPath)
        {
            if (inputPath == null)
            {
                throw new ArgumentNullException(nameof(inputPath));
            }

            this.handle = Ffi.Open(Encoding.UTF8.GetBytes(inputPath + "\0"), out int error);
            if (this.handle == null || this.handle.IsInvalid)
            {
                throw XmfProgress.ToException(error);
            }
        }

        /// <summary>Chooses the new codec. The default is VP8.</summary>
        /// <returns>False if the value is unknown.</returns>
        public bool SetCodec(XmfRecorderCodec codec) => Ffi.SetCodec(this.handle, (uint)codec);

        /// <summary>
        /// Chooses the format of the new file, whatever its name is. The default is <see cref="XmfConverterFormat.Auto"/>.
        /// </summary>
        /// <returns>False if the value is unknown.</returns>
        public bool SetFormat(XmfConverterFormat format) => Ffi.SetFormat(this.handle, (uint)format);

        /// <summary>Sets the quality, from 1 to 10. The default is 5.</summary>
        /// <returns>False for another value.</returns>
        public bool SetQuality(uint quality) => Ffi.SetQuality(this.handle, quality);

        /// <summary>
        /// Tells how many pictures there are per second, at most. This only changes the bitrate: no picture is left out. The default
        /// is 24, and it has no more effect above 30.
        /// </summary>
        /// <returns>False for 0.</returns>
        public bool SetFrameRate(uint frameRate) => Ffi.SetFrameRate(this.handle, frameRate);

        /// <summary>
        /// Sets the longest time between two key frames, where players can seek to, in milliseconds. The default is 10 seconds. A
        /// still screen can have longer times.
        /// </summary>
        /// <returns>False for 0.</returns>
        public bool SetKeyFrameInterval(uint interval) => Ffi.SetKeyFrameInterval(this.handle, interval);

        /// <summary>
        /// Sets the largest number of threads, from 1 to 8, or 0 to choose it, which is the default: half of the processors, and fewer
        /// for very large pictures. The new file is the same with any number.
        /// </summary>
        /// <remarks>
        /// Each thread converts a part of the recording, of at least one minute, which starts at a key frame. So a short recording, or
        /// one with few key frames, uses fewer threads. Each one needs memory: about 60 MB for pictures of 1920x1200, and 220 MB in 4K.
        /// </remarks>
        /// <returns>False for another value.</returns>
        public bool SetThreads(uint threads) => Ffi.SetThreads(this.handle, threads);

        /// <summary>
        /// Tells what the new file cannot have, for the codec and the format that are set. MP4 files can have one sound, which must be in Opus, the events,
        /// and the tags about the whole file. They cannot have the rest, such as chapters and subtitles. From an MP4 file, only the
        /// same can be copied, also to WebM. Old Apple devices do not play Opus in MP4 files: they show the video without sound, and
        /// this is not a loss here. WebM files cannot have attached files or covers, nor subtitles of another kind than WebVTT, such as SRT.
        /// Matroska files can have all this: they only lose the transparency, some of the colors, and the tracks of an MP4 file that
        /// have no place there.
        /// </summary>
        /// <remarks>
        /// This only looks at the headers and at the first picture. So it does not tell that MP4 files cannot have events of more than
        /// 65,535 bytes with their kind: the end of the text is cut, and an event whose kind is too long is left out.
        /// </remarks>
        /// <param name="outputPath">
        /// The one that <see cref="Run"/> will get, since its name can tell the format. The file does not have to exist. Null counts as a
        /// name without a known end.
        /// </param>
        public XmfConverterLosses GetLosses(string outputPath)
        {
            byte[] path = outputPath == null ? null : Encoding.UTF8.GetBytes(outputPath + "\0");
            return (XmfConverterLosses)Ffi.GetLosses(this.handle, path);
        }

        /// <summary>
        /// How many pictures of the recording the last <see cref="Run"/> could not decode. They are left out, and the one before stays
        /// on the screen.
        /// </summary>
        public ulong LostPictures => Ffi.GetLostPictures(this.handle);

        /// <summary>
        /// Writes the new file. This can take minutes for a long recording, so do not call it on the thread of a window.
        /// </summary>
        /// <remarks>
        /// The new file appears when it is complete: until then, it is in the same folder with ".part" after its name. After an
        /// exception, there is no new file, and one that was there before is the same.
        /// </remarks>
        /// <param name="outputPath">
        /// Path of the new file. One that is already there is replaced, but it cannot be the recording. The end of the name can tell the
        /// format, see <see cref="XmfConverterFormat"/>.
        /// </param>
        /// <param name="progress">
        /// Receives a number from 0 to 1, several times per second. If it throws an exception, the conversion stops, and this method
        /// throws the same one.
        /// </param>
        /// <param name="cancellationToken">Stops the conversion.</param>
        /// <exception cref="InvalidOperationException">
        /// The new file would be WebM with H.264, which is not possible. Nothing is written.
        /// </exception>
        /// <exception cref="OperationCanceledException">The token stopped the conversion.</exception>
        /// <exception cref="XmfWebMException">The recording cannot be read, or the new file cannot be written.</exception>
        /// <exception cref="XmfDecodeException">
        /// No picture can be decoded, or the new codec does not support the size of a picture.
        /// </exception>
        public void Run(string outputPath, IProgress<double> progress = null, CancellationToken cancellationToken = default)
        {
            if (outputPath == null)
            {
                throw new ArgumentNullException(nameof(outputPath));
            }

            byte[] path = Encoding.UTF8.GetBytes(outputPath + "\0");
            int result = XmfProgress.Run(
                (report, context) => Ffi.Run(this.handle, path, report, context),
                progress,
                cancellationToken);
            if (result == (int)XmfWebMError.Argument)
            {
                // The other arguments are always right.
                throw new InvalidOperationException("WebM files cannot have H.264. Use a name that ends with .mp4 or .mkv, or another codec.");
            }

            if (result < 0)
            {
                throw XmfProgress.ToException(result);
            }
        }

        public void Dispose()
        {
            this.handle.Dispose();
        }
    }
}
