using Microsoft.Win32.SafeHandles;
using System;
using System.Runtime.InteropServices;
using System.Text;

namespace Devolutions.Cadeau
{
    /// <summary>
    /// Reads the frames of an MP4 file, from the start or from any time. It is used like <see cref="XmfWebMReader"/>, with the
    /// same types. A reader can be used from any thread, but only by one at a time.
    /// </summary>
    /// <remarks>
    /// The first track is the first video of the file, which must be H.264. If the file has them, these tracks follow: its first
    /// sound in Opus, and the events of <see cref="XmfRecorder"/>. Sound in AAC and subtitles are not read. The file may be cut
    /// short, or be a recording that is still being written. The reader then has what was there when it was opened.
    /// </remarks>
    public sealed class XmfMp4Reader : IDisposable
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

        private static class Ffi
        {
            private const string Lib = "xmf";

            [DllImport(Lib, EntryPoint = "XmfMp4Reader_Open")]
            public static extern ReaderHandle Open(byte[] path, out int error);

            [DllImport(Lib, EntryPoint = "XmfMp4Reader_Close")]
            public static extern void Close(IntPtr reader);

            [DllImport(Lib, EntryPoint = "XmfMp4Reader_GetTrackCount")]
            public static extern uint GetTrackCount(ReaderHandle reader);

            [DllImport(Lib, EntryPoint = "XmfMp4Reader_GetTrack")]
            public static extern int GetTrack(ReaderHandle reader, uint track, ref XmfWebMTrackInfo info);

            [DllImport(Lib, EntryPoint = "XmfMp4Reader_GetDuration")]
            public static extern ulong GetDuration(ReaderHandle reader);

            [DllImport(Lib, EntryPoint = "XmfMp4Reader_GetTagCount")]
            public static extern uint GetTagCount(ReaderHandle reader);

            [DllImport(Lib, EntryPoint = "XmfMp4Reader_GetTag")]
            public static extern int GetTag(ReaderHandle reader, uint index, ref XmfWebMTagInfo tag);

            [DllImport(Lib, EntryPoint = "XmfMp4Reader_SetTrackEnabled")]
            public static extern int SetTrackEnabled(ReaderHandle reader, uint track, [MarshalAs(UnmanagedType.U1)] bool enabled);

            [DllImport(Lib, EntryPoint = "XmfMp4Reader_NextFrame")]
            public static extern int NextFrame(ReaderHandle reader, ref XmfWebMFrame frame);

            [DllImport(Lib, EntryPoint = "XmfMp4Reader_Seek")]
            public static extern int Seek(ReaderHandle reader, ulong time, out ulong keyTime);
        }

        /// <summary>Opens a file. Other programs can still write to it.</summary>
        /// <exception cref="XmfWebMException">
        /// The file cannot be opened, or is not an MP4 file with H.264 video.
        /// </exception>
        public XmfMp4Reader(string path)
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
                    XmfWebMTrackInfo info = new XmfWebMTrackInfo { StructSize = (uint)Marshal.SizeOf<XmfWebMTrackInfo>() };
                    XmfWebMException.Check(Ffi.GetTrack(this.handle, (uint)index + 1, ref info));
                    this.tracks[index] = XmfWebMTrack.From(info);
                }
            }
            catch
            {
                this.handle.Dispose();
                throw;
            }
        }

        /// <summary>The tracks that can be read.</summary>
        public XmfWebMTrack[] Tracks => (XmfWebMTrack[])this.tracks.Clone();

        /// <summary>Time at which the last frame ends, in nanoseconds.</summary>
        public ulong Duration => Ffi.GetDuration(this.handle);

        /// <summary>Returns the tags, which are about the whole file.</summary>
        public XmfWebMTag[] GetTags()
        {
            XmfWebMTag[] tags = new XmfWebMTag[Ffi.GetTagCount(this.handle)];
            for (int index = 0; index < tags.Length; index++)
            {
                XmfWebMTagInfo info = new XmfWebMTagInfo { StructSize = (uint)Marshal.SizeOf<XmfWebMTagInfo>() };
                XmfWebMException.Check(Ffi.GetTag(this.handle, (uint)index, ref info));
                tags[index] = XmfWebMTag.From(info);
            }

            return tags;
        }

        /// <summary>
        /// Skips the frames of a track, or returns them again. All the tracks are enabled at first. <see cref="Seek"/> still uses
        /// the key frames of the video when it is disabled.
        /// </summary>
        /// <param name="track">Number of the track, from 1.</param>
        /// <param name="isEnabled">Whether to return its frames.</param>
        public void SetTrackEnabled(uint track, bool isEnabled)
        {
            XmfWebMException.Check(Ffi.SetTrackEnabled(this.handle, track, isEnabled));
        }

        /// <summary>
        /// Reads the next frame, and returns false at the end of the file. The frames of all the tracks are in the order of their
        /// times. For H.264, it has start codes, as <see cref="XmfVideoDecoder"/> needs. An event has the form that it has in
        /// WebM: its kind is the identifier of a WebVTT cue, and it always lasts one second.
        /// </summary>
        /// <exception cref="XmfWebMException">
        /// The file is damaged, or cannot be read. In the first case, the next call gives the frame after the damaged one. In the
        /// second one, it tries to read the same frame again.
        /// </exception>
        public bool TryReadFrame(out XmfWebMFrame frame)
        {
            frame = new XmfWebMFrame { StructSize = (uint)Marshal.SizeOf<XmfWebMFrame>() };
            return XmfWebMException.Check(Ffi.NextFrame(this.handle, ref frame)) != 0;
        }

        /// <summary>
        /// Moves to the last key frame at or before a time in nanoseconds, or to the first one if they are all later. Returns
        /// its time, or null if there is none and the position did not change.
        /// </summary>
        public ulong? Seek(ulong time)
        {
            return XmfWebMException.Check(Ffi.Seek(this.handle, time, out ulong keyTime)) != 0 ? keyTime : (ulong?)null;
        }

        public void Dispose()
        {
            this.handle.Dispose();
        }
    }
}
