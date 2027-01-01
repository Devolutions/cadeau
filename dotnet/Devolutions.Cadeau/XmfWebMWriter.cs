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

            [DllImport(Lib, EntryPoint = "XmfWebMWriter_WriteText")]
            public static extern int WriteText(WriterHandle writer, uint track, ulong time, ulong duration, byte[] text);

            [DllImport(Lib, EntryPoint = "XmfWebMWriter_AddChapter")]
            public static extern int AddChapter(WriterHandle writer, ref XmfWebMChapterInfo chapter);

            [DllImport(Lib, EntryPoint = "XmfWebMWriter_AddTag")]
            public static extern int AddTag(WriterHandle writer, ref XmfWebMTagInfo tag);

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
                Encoding = (uint)track.Encoding,
                Flags = track.Flags,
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
        /// In nanoseconds, or 0. It is stored for text. For the other frames, it is only used for the duration of the file: without
        /// it, the file ends when its last frame starts.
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

        /// <summary>
        /// Writes a frame of <see cref="XmfVpxEncoder"/>. If it has transparency, the track must have
        /// <see cref="XmfWebMTrack.IsTransparent"/>.
        /// </summary>
        /// <param name="track">Number of the track.</param>
        /// <param name="encoded">Frame to write.</param>
        /// <param name="time">In nanoseconds, unlike the times of the encoder.</param>
        /// <param name="duration">In nanoseconds, or 0. See the other method.</param>
        /// <exception cref="XmfWebMException">The frame cannot be written.</exception>
        public void WriteFrame(uint track, XmfVpxEncodedFrame encoded, ulong time, ulong duration = 0)
        {
            if (encoded == null)
            {
                throw new ArgumentNullException(nameof(encoded));
            }

            // The memory of a null array has no address.
            GCHandle data = GCHandle.Alloc(encoded.Data, GCHandleType.Pinned);
            GCHandle alpha = GCHandle.Alloc(encoded.Alpha, GCHandleType.Pinned);
            try
            {
                XmfWebMFrame frame = new XmfWebMFrame
                {
                    Track = track,
                    Flags = encoded.IsKeyFrame ? 1u : 0u,
                    Time = time,
                    Duration = duration,
                    Data = data.AddrOfPinnedObject(),
                    Size = (UIntPtr)encoded.Data.Length,
                    Alpha = alpha.AddrOfPinnedObject(),
                    AlphaSize = (UIntPtr)(encoded.Alpha?.Length ?? 0),
                };
                this.WriteFrame(frame);
            }
            finally
            {
                data.Free();
                alpha.Free();
            }
        }

        /// <summary>Writes a frame, such as one from <see cref="XmfWebMReader.TryReadFrame"/>. Its data is copied.</summary>
        /// <exception cref="XmfWebMException">The frame cannot be written.</exception>
        public void WriteFrame(XmfWebMFrame frame)
        {
            frame.StructSize = (uint)Marshal.SizeOf<XmfWebMFrame>();
            XmfWebMException.Check(Ffi.WriteFrame(this.handle, ref frame));
        }

        /// <summary>Writes a text of a text track. The order is the same as for the frames.</summary>
        /// <param name="track">Number of the track.</param>
        /// <param name="text">Text. See <see cref="XmfWebMCue"/> for the characters that need care.</param>
        /// <param name="time">In nanoseconds.</param>
        /// <param name="duration">In nanoseconds, or 0 if it is unknown: players may then not show the text.</param>
        /// <exception cref="XmfWebMException">The text cannot be written.</exception>
        /// <remarks>
        /// The texts of a track of metadata are events. A finished file also has a list of them at its end, for players: a program
        /// that changes the text of an event without making another file must change both.
        /// </remarks>
        public void WriteText(uint track, string text, ulong time, ulong duration)
        {
            byte[] bytes = ToText(text ?? throw new ArgumentNullException(nameof(text)));
            XmfWebMException.Check(Ffi.WriteText(this.handle, track, time, duration, bytes));
        }

        /// <summary>
        /// Adds a chapter, at any time and in any order. They are written by <see cref="Finish"/>, hence are lost without it, and
        /// nothing tells where they are in a live stream. For events, a text track is safer.
        /// </summary>
        /// <exception cref="XmfWebMException">The times are not valid, or the output is complete.</exception>
        public void AddChapter(XmfWebMChapter chapter)
        {
            Pass(chapter, (ref XmfWebMChapterInfo info) => Ffi.AddChapter(this.handle, ref info));
        }

        /// <summary>
        /// Adds a tag. Those that come after the first frame are written by <see cref="Finish"/>, like the chapters.
        /// </summary>
        /// <exception cref="XmfWebMException">There is no name, no value or no such track, or the output is complete.</exception>
        public void AddTag(XmfWebMTag tag)
        {
            Pass(tag, (ref XmfWebMTagInfo info) => Ffi.AddTag(this.handle, ref info));
        }

        /// <summary>Completes and closes the output. The writer can only be disposed after this, even if it fails.</summary>
        /// <exception cref="XmfWebMException">There is no frame, or the output failed.</exception>
        public void Finish()
        {
            XmfWebMException.Check(Ffi.Finish(this.handle));
        }

        internal delegate int ChapterCall(ref XmfWebMChapterInfo info);

        internal delegate int TagCall(ref XmfWebMTagInfo info);

        /// <summary>Gives a chapter to a function of the library.</summary>
        internal static void Pass(XmfWebMChapter chapter, ChapterCall call)
        {
            if (chapter == null)
            {
                throw new ArgumentNullException(nameof(chapter));
            }

            XmfWebMChapterInfo info = new XmfWebMChapterInfo
            {
                StructSize = (uint)Marshal.SizeOf<XmfWebMChapterInfo>(),
                Start = chapter.Start,
                End = chapter.End,
            };
            GCHandle title = GCHandle.Alloc(ToText(chapter.Title), GCHandleType.Pinned);
            GCHandle language = GCHandle.Alloc(ToText(chapter.Language), GCHandleType.Pinned);
            GCHandle id = GCHandle.Alloc(ToText(chapter.Id), GCHandleType.Pinned);
            try
            {
                info.Title = title.AddrOfPinnedObject();
                info.Language = language.AddrOfPinnedObject();
                info.Id = id.AddrOfPinnedObject();
                XmfWebMException.Check(call(ref info));
            }
            finally
            {
                title.Free();
                language.Free();
                id.Free();
            }
        }

        /// <summary>Gives a tag to a function of the library.</summary>
        internal static void Pass(XmfWebMTag tag, TagCall call)
        {
            if (tag == null)
            {
                throw new ArgumentNullException(nameof(tag));
            }

            XmfWebMTagInfo info = new XmfWebMTagInfo
            {
                StructSize = (uint)Marshal.SizeOf<XmfWebMTagInfo>(),
                Track = tag.Track,
                DataSize = (UIntPtr)(tag.Data?.Length ?? 0),
                Flags = tag.IsDefault ? 0u : 1u,
            };
            GCHandle name = GCHandle.Alloc(ToText(tag.Name), GCHandleType.Pinned);
            GCHandle value = GCHandle.Alloc(ToText(tag.Value), GCHandleType.Pinned);
            GCHandle language = GCHandle.Alloc(ToText(tag.Language), GCHandleType.Pinned);
            GCHandle data = GCHandle.Alloc(tag.Data, GCHandleType.Pinned);
            try
            {
                info.Name = name.AddrOfPinnedObject();
                info.Value = value.AddrOfPinnedObject();
                info.Language = language.AddrOfPinnedObject();
                info.Data = data.AddrOfPinnedObject();
                XmfWebMException.Check(call(ref info));
            }
            finally
            {
                name.Free();
                value.Free();
                language.Free();
                data.Free();
            }
        }

        internal static byte[] ToText(string text)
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
