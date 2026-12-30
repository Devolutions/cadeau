using Microsoft.Win32.SafeHandles;
using System;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;

namespace Devolutions.Cadeau
{
    public enum XmfWebMError
    {
        None = 0,

        /// <summary>The file cannot be opened.</summary>
        Open = -1001,

        /// <summary>The file is not a WebM file, or it is damaged.</summary>
        InvalidFile = -1002,

        /// <summary>The file cannot be written.</summary>
        Write = -1003,

        /// <summary>The file ends in the middle of its headers. If it is still being written, try again later.</summary>
        IncompleteFile = -1004,

        /// <summary>The file cannot be read.</summary>
        Read = -1005,

        /// <summary>An argument is not valid.</summary>
        Argument = -1006,

        /// <summary>Internal error.</summary>
        Internal = -1007,
    }

    public class XmfWebMException : IOException
    {
        public XmfWebMError Error { get; }

        public XmfWebMException(XmfWebMError error)
            : base($"WebM error: {error}")
        {
            this.Error = error;
        }

        internal static int Check(int result)
        {
            return result >= 0 ? result : throw new XmfWebMException((XmfWebMError)result);
        }
    }

    public enum XmfWebMTrackType : uint
    {
        Video = 1,
        Audio = 2,
    }

    public enum XmfWebMCodec : uint
    {
        /// <summary>Another codec, named by <see cref="XmfWebMTrack.CodecId"/>.</summary>
        Other = 0,
        VP8 = 1,
        VP9 = 2,
        AV1 = 3,
        Opus = 4,
        Vorbis = 5,
    }

    /// <summary>Settings of a track. Those that do not apply to it are 0 or null.</summary>
    public sealed class XmfWebMTrack
    {
        public XmfWebMTrackType Type { get; internal set; }

        public XmfWebMCodec Codec { get; internal set; }

        /// <summary>Name of the codec in the file, such as "V_VP8".</summary>
        public string CodecId { get; internal set; }

        /// <summary>Data that the decoder needs before the first frame, or null.</summary>
        public byte[] CodecPrivate { get; internal set; }

        public string Name { get; internal set; }

        /// <summary>Language, such as "fr-CA" or "fre". Null usually means English.</summary>
        public string Language { get; internal set; }

        public uint Width { get; internal set; }

        public uint Height { get; internal set; }

        /// <summary>Width at which players show the pictures, or 0 if it is the same.</summary>
        public uint DisplayWidth { get; internal set; }

        /// <summary>Height at which players show the pictures, or 0 if it is the same.</summary>
        public uint DisplayHeight { get; internal set; }

        /// <summary>Whether the colors use the full range, or null if it is unknown.</summary>
        public bool? IsFullRange { get; internal set; }

        public uint Channels { get; internal set; }

        /// <summary>In Hz.</summary>
        public double SamplingFrequency { get; internal set; }

        /// <summary>Nanoseconds to remove from the start of the decoded sound.</summary>
        public ulong CodecDelay { get; internal set; }

        /// <summary>Nanoseconds to decode before the sound is right, after a seek.</summary>
        public ulong SeekPreRoll { get; internal set; }

        /// <summary>Nanoseconds between two frames, or 0 if this is not constant or unknown.</summary>
        public ulong DefaultDuration { get; internal set; }
    }

    /// <summary>
    /// Encoded frame. Its data belongs to the reader, and is valid until the next call to it. Times are in nanoseconds.
    /// </summary>
    [StructLayout(LayoutKind.Sequential)]
    public struct XmfWebMFrame
    {
        internal uint StructSize;

        /// <summary>Number of the track: 1 for the first one of <see cref="XmfWebMReader.Tracks"/>.</summary>
        public uint Track;

        private uint flags;

        private uint reserved;

        public ulong Time;

        /// <summary>0 if it is unknown.</summary>
        public ulong Duration;

        /// <summary>Nanoseconds to remove from the end of the decoded sound, or from its start if negative.</summary>
        public long DiscardPadding;

        public IntPtr Data;

        public UIntPtr Size;

        /// <summary>Whether decoding can start at this frame.</summary>
        public bool IsKeyFrame => (this.flags & 1) != 0;

        /// <summary>Copies the data, which must still be valid.</summary>
        public byte[] ToArray()
        {
            byte[] data = new byte[checked((int)this.Size)];
            Marshal.Copy(this.Data, data, 0, data.Length);
            return data;
        }
    }

    /// <summary>
    /// Reads the frames of a WebM file, from the start or from any time. The file may be cut short, or be a recording that is
    /// still being written. It does not need an index. A reader can be used from any thread, but only by one at a time.
    /// </summary>
    public sealed class XmfWebMReader : IDisposable
    {
        private readonly ReaderHandle handle;

        private readonly XmfWebMTrack[] tracks;

        private sealed class ReaderHandle : SafeHandleZeroOrMinusOneIsInvalid
        {
            private ReaderHandle() : base(ownsHandle: true) { }

            protected override bool ReleaseHandle()
            {
                Ffi.Close(this.handle);
                return true;
            }
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct TrackInfo
        {
            public uint StructSize;
            public uint Type;
            public uint Codec;
            public uint Width;
            public uint Height;
            public uint DisplayWidth;
            public uint DisplayHeight;
            public uint ColorPrimaries;
            public uint ColorTransfer;
            public uint ColorMatrix;
            public uint ColorRange;
            public uint Channels;
            public double SamplingFrequency;
            public ulong CodecDelay;
            public ulong SeekPreRoll;
            public ulong DefaultDuration;
            public IntPtr CodecPrivate;
            public UIntPtr CodecPrivateSize;
            public IntPtr CodecId;
            public IntPtr Name;
            public IntPtr Language;
        }

        private static class Ffi
        {
            private const string Lib = "xmf";

            [DllImport(Lib, EntryPoint = "XmfWebMReader_Open")]
            public static extern ReaderHandle Open(byte[] path, out int error);

            [DllImport(Lib, EntryPoint = "XmfWebMReader_Close")]
            public static extern void Close(IntPtr reader);

            [DllImport(Lib, EntryPoint = "XmfWebMReader_GetTrackCount")]
            public static extern uint GetTrackCount(ReaderHandle reader);

            [DllImport(Lib, EntryPoint = "XmfWebMReader_GetTrack")]
            public static extern int GetTrack(ReaderHandle reader, uint track, ref TrackInfo info);

            [DllImport(Lib, EntryPoint = "XmfWebMReader_GetDuration")]
            public static extern ulong GetDuration(ReaderHandle reader);

            [DllImport(Lib, EntryPoint = "XmfWebMReader_NextFrame")]
            public static extern int NextFrame(ReaderHandle reader, ref XmfWebMFrame frame);

            [DllImport(Lib, EntryPoint = "XmfWebMReader_Seek")]
            public static extern int Seek(ReaderHandle reader, ulong time, out ulong keyTime);

            [DllImport(Lib, EntryPoint = "XmfWebMReader_Refresh")]
            public static extern int Refresh(ReaderHandle reader);
        }

        /// <summary>Opens a file. Other programs can still write to it.</summary>
        /// <exception cref="XmfWebMException">The file cannot be opened, or is not a WebM file.</exception>
        public XmfWebMReader(string path)
        {
            if (path == null)
            {
                throw new ArgumentNullException(nameof(path));
            }

            this.handle = Ffi.Open(Encoding.UTF8.GetBytes(path + "\0"), out int error);
            if (this.handle == null || this.handle.IsInvalid)
            {
                throw new XmfWebMException((XmfWebMError)error);
            }

            try
            {
                this.tracks = new XmfWebMTrack[Ffi.GetTrackCount(this.handle)];
                for (int index = 0; index < this.tracks.Length; index++)
                {
                    this.tracks[index] = this.ReadTrack((uint)index + 1);
                }
            }
            catch
            {
                this.handle.Dispose();
                throw;
            }
        }

        /// <summary>The video and audio tracks. Others are ignored.</summary>
        public XmfWebMTrack[] Tracks => (XmfWebMTrack[])this.tracks.Clone();

        /// <summary>
        /// Duration in nanoseconds, or 0 if the file does not tell it, like a recording that is not finished.
        /// </summary>
        public ulong Duration => Ffi.GetDuration(this.handle);

        public void Dispose()
        {
            this.handle.Dispose();
        }

        /// <summary>
        /// Reads the next frame, and returns false at the end of the file. The frames are in the order of the file.
        /// </summary>
        /// <exception cref="XmfWebMException">
        /// The file is damaged, or cannot be read. In the first case, the next call continues after the damaged part if it can
        /// be found, and otherwise returns false.
        /// </exception>
        public bool TryReadFrame(out XmfWebMFrame frame)
        {
            frame = new XmfWebMFrame { StructSize = (uint)Marshal.SizeOf<XmfWebMFrame>() };
            return XmfWebMException.Check(Ffi.NextFrame(this.handle, ref frame)) != 0;
        }

        /// <summary>
        /// Moves to the last key frame at or before a time in nanoseconds, or to the first one if they are all later. Returns
        /// its time, or null if there is none and the position is the start of the file.
        ///
        /// It is a key frame of the first video track, or of the first audio track when there is no video.
        /// </summary>
        /// <exception cref="XmfWebMException">The file cannot be read.</exception>
        public ulong? Seek(ulong time)
        {
            return XmfWebMException.Check(Ffi.Seek(this.handle, time, out ulong keyTime)) != 0 ? keyTime : (ulong?)null;
        }

        /// <summary>
        /// Looks for what was added to a file that is still being written, so that <see cref="TryReadFrame"/> can return it.
        /// The position does not change.
        /// </summary>
        /// <exception cref="XmfWebMException">The file cannot be read.</exception>
        public void Refresh()
        {
            XmfWebMException.Check(Ffi.Refresh(this.handle));
        }

        private XmfWebMTrack ReadTrack(uint number)
        {
            TrackInfo info = new TrackInfo { StructSize = (uint)Marshal.SizeOf<TrackInfo>() };
            XmfWebMException.Check(Ffi.GetTrack(this.handle, number, ref info));
            return new XmfWebMTrack
            {
                Type = (XmfWebMTrackType)info.Type,
                Codec = (XmfWebMCodec)info.Codec,
                CodecId = ReadText(info.CodecId),
                CodecPrivate = info.CodecPrivate == IntPtr.Zero ? null : ReadBytes(info.CodecPrivate, checked((int)info.CodecPrivateSize)),
                Name = ReadText(info.Name),
                Language = ReadText(info.Language),
                Width = info.Width,
                Height = info.Height,
                DisplayWidth = info.DisplayWidth,
                DisplayHeight = info.DisplayHeight,
                IsFullRange = info.ColorRange == 0 ? (bool?)null : info.ColorRange == 2,
                Channels = info.Channels,
                SamplingFrequency = info.SamplingFrequency,
                CodecDelay = info.CodecDelay,
                SeekPreRoll = info.SeekPreRoll,
                DefaultDuration = info.DefaultDuration,
            };
        }

        private static byte[] ReadBytes(IntPtr data, int size)
        {
            byte[] bytes = new byte[size];
            Marshal.Copy(data, bytes, 0, size);
            return bytes;
        }

        // Marshal.PtrToStringUTF8 is not in .NET Standard 2.0.
        private static string ReadText(IntPtr text)
        {
            if (text == IntPtr.Zero)
            {
                return null;
            }

            int length = 0;
            while (Marshal.ReadByte(text, length) != 0)
            {
                length++;
            }

            return Encoding.UTF8.GetString(ReadBytes(text, length));
        }
    }
}
