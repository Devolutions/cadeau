using Microsoft.Win32.SafeHandles;
using System;
using System.Runtime.ExceptionServices;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

namespace Devolutions.Cadeau
{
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

        /// <summary>The files that are attached to a Matroska file.</summary>
        Attachments = 128,
    }

    /// <summary>
    /// Encodes the video of a recording again with another codec, and copies the rest: for example VP8 in WebM to H.264 in MP4, or
    /// to AV1 in WebM. A converter can be used from any thread, but only by one at a time.
    /// </summary>
    /// <remarks>
    /// It reads a WebM file (VP8, VP9 or AV1) or an MP4 file (H.264). Each picture loses some quality, as with any encoder. All the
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

        [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
        [return: MarshalAs(UnmanagedType.U1)]
        private delegate bool ProgressFunction(IntPtr context, ulong done, ulong total);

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

            [DllImport(Lib, EntryPoint = "XmfConverter_SetQuality")]
            [return: MarshalAs(UnmanagedType.U1)]
            public static extern bool SetQuality(ConverterHandle converter, uint quality);

            [DllImport(Lib, EntryPoint = "XmfConverter_SetFrameRate")]
            [return: MarshalAs(UnmanagedType.U1)]
            public static extern bool SetFrameRate(ConverterHandle converter, uint frameRate);

            [DllImport(Lib, EntryPoint = "XmfConverter_SetKeyFrameInterval")]
            [return: MarshalAs(UnmanagedType.U1)]
            public static extern bool SetKeyFrameInterval(ConverterHandle converter, uint interval);

            [DllImport(Lib, EntryPoint = "XmfConverter_GetLosses")]
            public static extern uint GetLosses(ConverterHandle converter);

            [DllImport(Lib, EntryPoint = "XmfConverter_Run")]
            public static extern int Run(ConverterHandle converter, byte[] outputPath, ProgressFunction progress, IntPtr context);

            [DllImport(Lib, EntryPoint = "XmfConverter_GetLostPictures")]
            public static extern ulong GetLostPictures(ConverterHandle converter);
        }

        /// <summary>Opens a WebM or MP4 file. Its content tells which one it is, and not its name.</summary>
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
                throw ToException(error);
            }
        }

        /// <summary>
        /// Chooses the new codec, and so the format of the new file: MP4 for H.264, and WebM for the others. The default is VP8.
        /// </summary>
        /// <returns>False if the value is unknown.</returns>
        public bool SetCodec(XmfRecorderCodec codec) => Ffi.SetCodec(this.handle, (uint)codec);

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
        /// What the new file cannot have, for the codec that is set. MP4 files cannot have the sound, events, chapters and tags of a
        /// recording yet.
        /// </summary>
        public XmfConverterLosses Losses => (XmfConverterLosses)Ffi.GetLosses(this.handle);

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
        /// Path of the new file. One that is already there is replaced, but it cannot be the recording.
        /// </param>
        /// <param name="progress">
        /// Receives a number from 0 to 1, several times per second. If it throws an exception, the conversion stops, and this method
        /// throws the same one.
        /// </param>
        /// <param name="cancellationToken">Stops the conversion.</param>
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

            cancellationToken.ThrowIfCancellationRequested();
            var caller = new Caller(progress, cancellationToken);
            GCHandle context = GCHandle.Alloc(caller);
            int result;
            try
            {
                result = Ffi.Run(this.handle, Encoding.UTF8.GetBytes(outputPath + "\0"), Report, GCHandle.ToIntPtr(context));
            }
            finally
            {
                context.Free();
            }

            caller.Error?.Throw();
            if (result == (int)XmfWebMError.Cancelled)
            {
                throw new OperationCanceledException(cancellationToken);
            }

            if (result < 0)
            {
                throw ToException(result);
            }
        }

        public void Dispose()
        {
            this.handle.Dispose();
        }

        /// <summary>What the library gives back to <see cref="OnProgress"/>.</summary>
        private sealed class Caller
        {
            private readonly IProgress<double> progress;
            private readonly CancellationToken cancellationToken;

            public Caller(IProgress<double> progress, CancellationToken cancellationToken)
            {
                this.progress = progress;
                this.cancellationToken = cancellationToken;
            }

            /// <summary>Exception of the application, which must not go through the library.</summary>
            public ExceptionDispatchInfo Error { get; private set; }

            public bool Report(ulong done, ulong total)
            {
                try
                {
                    if (this.Error != null || this.cancellationToken.IsCancellationRequested)
                    {
                        return false;
                    }

                    this.progress?.Report(total == 0 ? 0 : Math.Min(1, (double)done / total));
                    return true;
                }
                catch (Exception exception)
                {
                    this.Error = ExceptionDispatchInfo.Capture(exception);
                    return false;
                }
            }
        }

        // The delegate stays alive, and its method is static, since iOS cannot call another one.
        private static readonly ProgressFunction Report = OnProgress;

        [MonoPInvokeCallback(typeof(ProgressFunction))]
        private static bool OnProgress(IntPtr context, ulong done, ulong total)
        {
            return ((Caller)GCHandle.FromIntPtr(context).Target).Report(done, total);
        }

        /// <summary>The compiler for iOS finds this attribute by its name.</summary>
        [AttributeUsage(AttributeTargets.Method)]
        private sealed class MonoPInvokeCallbackAttribute : Attribute
        {
            public MonoPInvokeCallbackAttribute(Type type) { }
        }

        private static Exception ToException(int error)
        {
            return error <= (int)XmfDecodeError.Argument && error > (int)XmfDecodeError.Argument - 99
                ? new XmfDecodeException((XmfDecodeError)error)
                : (Exception)new XmfWebMException((XmfWebMError)error);
        }
    }
}
