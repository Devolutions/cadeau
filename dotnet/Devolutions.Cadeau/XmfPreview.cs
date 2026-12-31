using Microsoft.Win32.SafeHandles;
using System;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;

namespace Devolutions.Cadeau
{
    public enum XmfPreviewMode : uint
    {
        /// <summary>
        /// The last key frame at or before the time. This is fast, but it can be some seconds earlier.
        /// </summary>
        KeyFrame = 0,

        /// <summary>
        /// What the screen shows at this time. All the pictures since the key frame are decoded, which can take much longer.
        /// </summary>
        Exact = 1,
    }

    /// <summary>Picture of an <see cref="XmfPreview"/>. It is valid until the next call with the same preview.</summary>
    [StructLayout(LayoutKind.Sequential)]
    public struct XmfPreviewPicture
    {
        internal uint StructSize;

        public uint Width;

        public uint Height;

        /// <summary>Bytes between the starts of two rows.</summary>
        public uint Step;

        /// <summary>Time at which the recording starts to show this picture, in nanoseconds.</summary>
        public ulong Time;

        /// <summary>Pixels of 4 bytes: blue, green, red and 255.</summary>
        public IntPtr Data;

        /// <summary>Copies the pixels, which stay valid.</summary>
        public byte[] ToArray()
        {
            byte[] pixels = new byte[checked((int)(this.Height * (ulong)this.Step))];
            if (pixels.Length > 0)
            {
                Marshal.Copy(this.Data, pixels, 0, pixels.Length);
            }

            return pixels;
        }

        /// <summary>Saves the picture. The extension chooses the format: PNG, WebP or BMP.</summary>
        /// <exception cref="IOException">The file cannot be written, or has another extension.</exception>
        public void SaveFile(string path)
        {
            if (path == null)
            {
                throw new ArgumentNullException(nameof(path));
            }

            if (!Ffi.SaveFile(Encoding.UTF8.GetBytes(path + "\0"), this.Data, this.Width, this.Height, this.Step))
            {
                throw new IOException("The picture cannot be saved.");
            }
        }

        private static class Ffi
        {
            [DllImport("xmf", EntryPoint = "XmfImage_SaveFile")]
            [return: MarshalAs(UnmanagedType.U1)]
            public static extern bool SaveFile(byte[] path, IntPtr data, uint width, uint height, uint step);
        }
    }

    /// <summary>
    /// Makes small pictures of a recording: a thumbnail, or several pictures spread over its duration. A preview can be used from
    /// any thread, but only by one at a time.
    /// </summary>
    /// <remarks>
    /// It reads the first video track of a WebM or MP4 file. The file can be a recording that is still being written: the preview
    /// then has what was there when it was opened. After an error, it can still be used for other times.
    /// </remarks>
    public sealed class XmfPreview : IDisposable
    {
        private readonly PreviewHandle handle;

        private sealed class PreviewHandle : SafeHandleZeroOrMinusOneIsInvalid
        {
            private PreviewHandle() : base(ownsHandle: true) { }

            protected override bool ReleaseHandle()
            {
                Ffi.Close(this.handle);
                return true;
            }
        }

        private static class Ffi
        {
            private const string Lib = "xmf";

            [DllImport(Lib, EntryPoint = "XmfPreview_Open")]
            public static extern PreviewHandle Open(byte[] path, out int error);

            [DllImport(Lib, EntryPoint = "XmfPreview_OpenWithKey")]
            public static extern PreviewHandle OpenWithKey(byte[] path, byte[] key, out int error);

            [DllImport(Lib, EntryPoint = "XmfPreview_Close")]
            public static extern void Close(IntPtr preview);

            [DllImport(Lib, EntryPoint = "XmfPreview_GetDuration")]
            public static extern ulong GetDuration(PreviewHandle preview);

            [DllImport(Lib, EntryPoint = "XmfPreview_GetPicture")]
            public static extern int GetPicture(PreviewHandle preview, ulong time, uint mode, uint maxWidth, uint maxHeight, ref XmfPreviewPicture picture);

            [DllImport(Lib, EntryPoint = "XmfPreview_GetFirstPicture")]
            public static extern int GetFirstPicture(PreviewHandle preview, uint maxWidth, uint maxHeight, ref XmfPreviewPicture picture);

            [DllImport(Lib, EntryPoint = "XmfPreview_SaveClip")]
            public static extern int SaveClip(PreviewHandle preview, byte[] path, uint count, ulong pictureDuration, uint maxWidth, uint maxHeight);
        }

        /// <summary>
        /// Opens a WebM or MP4 file. Its content tells which one it is, and not its name. Other programs can still write to it.
        /// </summary>
        /// <exception cref="XmfWebMException">
        /// The file cannot be read, has no video, or is encrypted (<see cref="XmfWebMError.Encoded"/>).
        /// </exception>
        /// <exception cref="XmfDecodeException">There is no decoder for the video.</exception>
        public XmfPreview(string path) : this(path, null, hasKey: false)
        {
        }

        /// <summary>
        /// Opens an encrypted WebM file. <see cref="XmfWebMReader.GetKeyId"/> tells which key it needs.
        /// </summary>
        /// <remarks>
        /// The pictures are not encrypted, nor are the images that the application saves: do not put them where others can see
        /// them. <see cref="SaveClip"/> encrypts the clip with the key of the recording, and gives it the same ID.
        ///
        /// This does not tell whether the key is right. The first picture or clip does, with <see cref="XmfWebMError.WrongKey"/>.
        /// The key is not used if the video is not encrypted: clips are then not encrypted.
        /// </remarks>
        /// <param name="path">Path of the file.</param>
        /// <param name="key">16 bytes.</param>
        /// <exception cref="XmfWebMException">
        /// The file cannot be read, has no video, or the native library has no encryption.
        /// </exception>
        /// <exception cref="XmfDecodeException">There is no decoder for the video.</exception>
        public XmfPreview(string path, byte[] key) : this(path, key, hasKey: true)
        {
        }

        private XmfPreview(string path, byte[] key, bool hasKey)
        {
            if (path == null)
            {
                throw new ArgumentNullException(nameof(path));
            }

            byte[] nativePath = Encoding.UTF8.GetBytes(path + "\0");
            int error;
            if (hasKey)
            {
                XmfWebMEncryption.CheckKey(key, nameof(key));
                this.handle = Ffi.OpenWithKey(nativePath, key, out error);
            }
            else
            {
                this.handle = Ffi.Open(nativePath, out error);
            }

            if (this.handle == null || this.handle.IsInvalid)
            {
                throw ToException(error);
            }
        }

        /// <summary>
        /// Duration in nanoseconds, or null if the file does not tell it, such as a WebM recording that is not finished.
        /// </summary>
        public ulong? Duration
        {
            get
            {
                ulong duration = Ffi.GetDuration(this.handle);
                return duration == 0 ? (ulong?)null : duration;
            }
        }

        /// <summary>Makes the picture of a time.</summary>
        /// <remarks>
        /// The picture keeps its shape, and is never larger than in the recording. To make several ones, call this with increasing
        /// times: pictures with the same key frame are then decoded only once.
        /// </remarks>
        /// <param name="time">
        /// In nanoseconds. Before the first picture, this gives the first one, and after the end the last one.
        /// </param>
        /// <param name="maxWidth">Largest width, or 0 for no limit.</param>
        /// <param name="maxHeight">Largest height, or 0 for no limit.</param>
        /// <param name="mode">Which picture to take.</param>
        /// <exception cref="XmfWebMException">
        /// The file is damaged or cannot be read, or <see cref="XmfWebMError.NoVideo"/>: it has no picture yet.
        /// </exception>
        /// <exception cref="XmfDecodeException">The picture cannot be decoded.</exception>
        public XmfPreviewPicture GetPicture(ulong time, uint maxWidth, uint maxHeight, XmfPreviewMode mode = XmfPreviewMode.KeyFrame)
        {
            XmfPreviewPicture picture = NewPicture();
            Check(Ffi.GetPicture(this.handle, time, (uint)mode, maxWidth, maxHeight, ref picture));
            return picture;
        }

        /// <summary>Makes the first picture that is not empty, for example for a list of recordings.</summary>
        /// <remarks>
        /// A picture is empty when 99 % of it has the same color, or nearly: it is black, for instance, or only has a mouse
        /// pointer. This looks at the first picture, then at key frames of the first 2 minutes, 20 at most. If there is no key
        /// frame but the first one, it looks at the 50 pictures after it instead. If all of them are empty, or damaged, this gives
        /// the first good one.
        /// </remarks>
        /// <param name="maxWidth">Largest width, or 0 for no limit.</param>
        /// <param name="maxHeight">Largest height, or 0 for no limit.</param>
        /// <exception cref="XmfWebMException">The file is damaged, cannot be read, or has no picture yet.</exception>
        /// <exception cref="XmfDecodeException">The picture cannot be decoded.</exception>
        public XmfPreviewPicture GetFirstPicture(uint maxWidth, uint maxHeight)
        {
            XmfPreviewPicture picture = NewPicture();
            Check(Ffi.GetFirstPicture(this.handle, maxWidth, maxHeight, ref picture));
            return picture;
        }

        /// <summary>
        /// Makes a short silent video of pictures that are spread over the recording, for example to show when the mouse is over
        /// an item of a list. It is a WebM file with VP9.
        /// </summary>
        /// <remarks>
        /// It starts with the picture of <see cref="GetFirstPicture"/>. The others are key frames, or exact pictures where there are
        /// not enough key frames. They all have the size of the first one, rounded down to an even one: those of another shape are
        /// in the middle, on black. Where a picture is damaged, the one before stays.
        /// </remarks>
        /// <param name="path">
        /// Path of the clip. A file that is already there is replaced, but it cannot be the recording. After an error in the
        /// middle, there is no file.
        /// </param>
        /// <param name="count">Number of pictures, from 1 to 1000.</param>
        /// <param name="pictureDuration">
        /// How long each one is shown, in nanoseconds: from 20 milliseconds to 1 minute.
        /// </param>
        /// <param name="maxWidth">Largest width, or 0 for no limit.</param>
        /// <param name="maxHeight">Largest height, or 0 for no limit.</param>
        /// <exception cref="XmfWebMException">The recording cannot be read, or the clip cannot be written.</exception>
        /// <exception cref="XmfDecodeException">No picture can be decoded.</exception>
        public void SaveClip(string path, uint count, ulong pictureDuration, uint maxWidth, uint maxHeight)
        {
            if (path == null)
            {
                throw new ArgumentNullException(nameof(path));
            }

            Check(Ffi.SaveClip(this.handle, Encoding.UTF8.GetBytes(path + "\0"), count, pictureDuration, maxWidth, maxHeight));
        }

        public void Dispose()
        {
            this.handle.Dispose();
        }

        private static XmfPreviewPicture NewPicture()
        {
            return new XmfPreviewPicture { StructSize = (uint)Marshal.SizeOf<XmfPreviewPicture>() };
        }

        private static void Check(int result)
        {
            if (result < 0)
            {
                throw ToException(result);
            }
        }

        private static Exception ToException(int error)
        {
            return error <= (int)XmfDecodeError.Argument && error > (int)XmfDecodeError.Argument - 99
                ? new XmfDecodeException((XmfDecodeError)error)
                : (Exception)new XmfWebMException((XmfWebMError)error);
        }
    }
}
