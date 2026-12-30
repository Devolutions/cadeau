using Microsoft.Win32.SafeHandles;
using System;
using System.Runtime.InteropServices;
using System.Text;

namespace Devolutions.Cadeau
{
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
            public static extern int GetTrack(ReaderHandle reader, uint track, ref XmfWebMTrackInfo info);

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
            XmfWebMTrackInfo info = new XmfWebMTrackInfo { StructSize = (uint)Marshal.SizeOf<XmfWebMTrackInfo>() };
            XmfWebMException.Check(Ffi.GetTrack(this.handle, number, ref info));
            return XmfWebMTrack.From(info);
        }
    }
}
