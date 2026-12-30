using Microsoft.Win32.SafeHandles;
using System;
using System.Runtime.InteropServices;
using System.Text;

namespace Devolutions.Cadeau
{
    /// <summary>
    /// Writes encoded frames to a WebM file or stream, such as those of <see cref="XmfVpxEncoder"/>. Add the tracks, write the
    /// frames, then call <see cref="Finish"/>. Without it, the last frames can be missing from the file, and so are its duration
    /// and its index: <see cref="XmfMuxer"/> can add these.
    /// </summary>
    /// <remarks>
    /// A writer can be used from any thread, but only by one at a time. When a thread gives the pictures and another one the
    /// sound, use a lock, and do not give sound that is older than the last picture.
    /// </remarks>
    public sealed class XmfWebMWriter : IDisposable
    {
        private readonly WriterHandle handle;

        private sealed class WriterHandle : SafeHandleZeroOrMinusOneIsInvalid
        {
            private WriterHandle() : base(ownsHandle: true) { }

            protected override bool ReleaseHandle()
            {
                Ffi.Free(this.handle);
                return true;
            }
        }

        private static class Ffi
        {
            private const string Lib = "xmf";

            [DllImport(Lib, EntryPoint = "XmfWebMWriter_New")]
            public static extern WriterHandle New();

            [DllImport(Lib, EntryPoint = "XmfWebMWriter_Free")]
            public static extern void Free(IntPtr writer);

            [DllImport(Lib, EntryPoint = "XmfWebMWriter_SetFileName")]
            public static extern int SetFileName(WriterHandle writer, byte[] path);

            [DllImport(Lib, EntryPoint = "XmfWebMWriter_SetBipBuffer")]
            public static extern int SetBipBuffer(WriterHandle writer, XmfBipBufferHandle buffer);

            [DllImport(Lib, EntryPoint = "XmfWebMWriter_SetCuesRoom")]
            public static extern int SetCuesRoom(WriterHandle writer, uint size);

            [DllImport(Lib, EntryPoint = "XmfWebMWriter_AddTrack")]
            public static extern int AddTrack(WriterHandle writer, ref XmfWebMTrackInfo info);

            [DllImport(Lib, EntryPoint = "XmfWebMWriter_WriteFrame")]
            public static extern int WriteFrame(WriterHandle writer, ref XmfWebMFrame frame);

            [DllImport(Lib, EntryPoint = "XmfWebMWriter_Finish")]
            public static extern int Finish(WriterHandle writer);
        }

        /// <summary>Writes to a file. It is created with the first frame, and replaces an existing one.</summary>
        public XmfWebMWriter(string path)
            : this()
        {
            this.CheckOrDispose(Ffi.SetFileName(this.handle, ToText(path ?? throw new ArgumentNullException(nameof(path)))));
        }

        /// <summary>Writes a live stream to a buffer. It has no duration.</summary>
        public XmfWebMWriter(XmfBipBuffer buffer)
            : this()
        {
            this.CheckOrDispose(Ffi.SetBipBuffer(this.handle, (buffer ?? throw new ArgumentNullException(nameof(buffer))).Handle));
        }

        private XmfWebMWriter()
        {
            this.handle = Ffi.New();
            if (this.handle == null || this.handle.IsInvalid)
            {
                throw new XmfWebMException(XmfWebMError.Internal);
            }
        }

        public void Dispose()
        {
            this.handle.Dispose();
        }

        /// <summary>
        /// Keeps room at the start of the file for the index of the key frames. Players can then seek as soon as they have the
        /// start of the file, for instance over HTTP.
        /// </summary>
        /// <param name="size">In bytes, up to 16 MiB. 65536 is a good value.</param>
        /// <exception cref="XmfWebMException">The size is too large, or a frame was already written.</exception>
        public void SetCuesRoom(uint size)
        {
            XmfWebMException.Check(Ffi.SetCuesRoom(this.handle, size));
        }

        /// <summary>
        /// Adds a track, and returns its number for <see cref="WriteFrame(uint, byte[], ulong, bool, ulong)"/>. This is only
        /// possible before the first frame.
        /// </summary>
        /// <remarks>
        /// Without <see cref="XmfWebMTrack.CodecPrivate"/>, the frames of other tracks wait in memory for the first one of this
        /// track: for a second at most with VP9, and without limit with AV1.
        /// </remarks>
        /// <exception cref="XmfWebMException">The settings are not valid.</exception>
        public uint AddTrack(XmfWebMTrack track)
        {
            if (track == null)
            {
                throw new ArgumentNullException(nameof(track));
            }

            XmfWebMColors colors = track.Colors ?? default;
            XmfWebMTrackInfo info = new XmfWebMTrackInfo
            {
                StructSize = (uint)Marshal.SizeOf<XmfWebMTrackInfo>(),
                Type = (uint)track.Type,
                Codec = (uint)track.Codec,
                Width = track.Width,
                Height = track.Height,
                DisplayWidth = track.DisplayWidth,
                DisplayHeight = track.DisplayHeight,
                ColorPrimaries = colors.Primaries,
                ColorTransfer = colors.Transfer,
                ColorMatrix = colors.Matrix,
                ColorRange = colors.IsFullRange == null ? 0u : colors.IsFullRange.Value ? 2u : 1u,
                Channels = track.Channels,
                SamplingFrequency = track.SamplingFrequency,
                CodecDelay = track.CodecDelay,
                SeekPreRoll = track.SeekPreRoll,
                DefaultDuration = track.DefaultDuration,
                CodecPrivateSize = (UIntPtr)(track.CodecPrivate?.Length ?? 0),
            };

            // The memory of a null array has no address.
            GCHandle codecPrivate = GCHandle.Alloc(track.CodecPrivate, GCHandleType.Pinned);
            GCHandle codecId = GCHandle.Alloc(ToText(track.CodecId), GCHandleType.Pinned);
            GCHandle name = GCHandle.Alloc(ToText(track.Name), GCHandleType.Pinned);
            GCHandle language = GCHandle.Alloc(ToText(track.Language), GCHandleType.Pinned);
            try
            {
                info.CodecPrivate = codecPrivate.AddrOfPinnedObject();
                info.CodecId = codecId.AddrOfPinnedObject();
                info.Name = name.AddrOfPinnedObject();
                info.Language = language.AddrOfPinnedObject();
                return (uint)XmfWebMException.Check(Ffi.AddTrack(this.handle, ref info));
            }
            finally
            {
                codecPrivate.Free();
                codecId.Free();
                name.Free();
                language.Free();
            }
        }

        /// <summary>Writes a frame.</summary>
        /// <param name="track">Number of the track.</param>
        /// <param name="data">Encoded data.</param>
        /// <param name="time">
        /// In nanoseconds. The frames of a track must come in the order of their times, or with the same time. A frame must not
        /// be older than the last picture either, or than the last frame when there is no video.
        /// </param>
        /// <param name="isKeyFrame">Whether decoding can start at this frame. It does not matter for sound.</param>
        /// <param name="duration">
        /// In nanoseconds, or 0. It is only used for the duration of the file. Without it, the file ends when its last frame starts.
        /// </param>
        /// <exception cref="XmfWebMException">
        /// The frame cannot be written. After <see cref="XmfWebMError.Write"/>, all the next calls fail too.
        /// </exception>
        public void WriteFrame(uint track, byte[] data, ulong time, bool isKeyFrame, ulong duration = 0)
        {
            if (data == null)
            {
                throw new ArgumentNullException(nameof(data));
            }

            GCHandle pinned = GCHandle.Alloc(data, GCHandleType.Pinned);
            try
            {
                XmfWebMFrame frame = new XmfWebMFrame
                {
                    Track = track,
                    Flags = isKeyFrame ? 1u : 0u,
                    Time = time,
                    Duration = duration,
                    Data = pinned.AddrOfPinnedObject(),
                    Size = (UIntPtr)data.Length,
                };
                this.WriteFrame(frame);
            }
            finally
            {
                pinned.Free();
            }
        }

        /// <summary>Writes a frame, such as one from <see cref="XmfWebMReader.TryReadFrame"/>. Its data is copied.</summary>
        /// <exception cref="XmfWebMException">The frame cannot be written.</exception>
        public void WriteFrame(XmfWebMFrame frame)
        {
            frame.StructSize = (uint)Marshal.SizeOf<XmfWebMFrame>();
            XmfWebMException.Check(Ffi.WriteFrame(this.handle, ref frame));
        }

        /// <summary>Completes and closes the output. The writer can only be disposed after this, even if it fails.</summary>
        /// <exception cref="XmfWebMException">There is no frame, or the output failed.</exception>
        public void Finish()
        {
            XmfWebMException.Check(Ffi.Finish(this.handle));
        }

        private static byte[] ToText(string text)
        {
            return text == null ? null : Encoding.UTF8.GetBytes(text + "\0");
        }

        private void CheckOrDispose(int result)
        {
            if (result < 0)
            {
                this.handle.Dispose();
                throw new XmfWebMException((XmfWebMError)result);
            }
        }
    }
}
