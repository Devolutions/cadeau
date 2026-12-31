using Microsoft.Win32.SafeHandles;
using System;
using System.Runtime.InteropServices;

namespace Devolutions.Cadeau
{
    /// <summary>
    /// Lets a viewer join a live recording after its start. It receives the bytes that the application reads from the
    /// <see cref="XmfBipBuffer"/> of a recorder, and keeps the header and what comes since the last key frame. H.264 recordings are
    /// not WebM, and are refused.
    /// </summary>
    /// <remarks>
    /// <para>Use one lock around both steps of each case. For each piece of the stream: <see cref="Write(byte[], int, int)"/>, then add
    /// the piece to what each viewer has to receive. For a new viewer: <see cref="GetStart(out ulong)"/>, then make this the first thing
    /// to receive. Otherwise, a piece can come in between, and the viewer misses it or gets it twice. Send the bytes outside of the
    /// lock.</para>
    /// <para>Use a key frame interval of 2 to 5 seconds: a viewer starts that much in the past at most, and this is also how much
    /// is in memory.</para>
    /// <para>Never skip a part of the stream for a viewer that is too slow: close the connection, or forget what waits and send a
    /// new start. See XmfLiveStream.h for what a web page must then do.</para>
    /// </remarks>
    public sealed class XmfLiveStream : IDisposable
    {
        private readonly LiveStreamHandle handle;

        private sealed class LiveStreamHandle : SafeHandleZeroOrMinusOneIsInvalid
        {
            private LiveStreamHandle() : base(ownsHandle: true) { }

            protected override bool ReleaseHandle()
            {
                Ffi.Free(this.handle);
                return true;
            }
        }

        private static class Ffi
        {
            private const string Lib = "xmf";

            [DllImport(Lib, EntryPoint = "XmfLiveStream_New")]
            public static extern LiveStreamHandle New(UIntPtr maxSize);

            [DllImport(Lib, EntryPoint = "XmfLiveStream_Free")]
            public static extern void Free(IntPtr stream);

            [DllImport(Lib, EntryPoint = "XmfLiveStream_Write")]
            public static extern unsafe int Write(LiveStreamHandle stream, byte* data, UIntPtr size);

            [DllImport(Lib, EntryPoint = "XmfLiveStream_GetStart")]
            public static extern int GetStart(LiveStreamHandle stream, out IntPtr data, out UIntPtr size, out ulong time);
        }

        /// <param name="maxSize">
        /// Largest size of a start, in bytes, or 0 for 64 MB. Above it, there is no start until the next key frame.
        /// </param>
        public XmfLiveStream(int maxSize = 0)
        {
            if (maxSize < 0)
            {
                throw new ArgumentOutOfRangeException(nameof(maxSize));
            }

            this.handle = Ffi.New((UIntPtr)(uint)maxSize);

            if (this.handle.IsInvalid)
            {
                throw new InvalidOperationException("XmfLiveStream_New failed");
            }
        }

        /// <summary>Adds the next bytes of the stream, from the first one. They can end anywhere.</summary>
        /// <exception cref="XmfWebMException">
        /// Some bytes are missing or damaged, another recording starts, or the header is larger than the limit. This is final: all the
        /// next calls fail too, and another recording needs a new object.
        /// </exception>
        public unsafe void Write(byte[] data, int offset, int count)
        {
            if (data == null)
            {
                throw new ArgumentNullException(nameof(data));
            }

            if (offset < 0 || count < 0 || count > data.Length - offset)
            {
                throw new ArgumentOutOfRangeException(nameof(count));
            }

            fixed (byte* start = data)
            {
                XmfWebMException.Check(Ffi.Write(this.handle, start + offset, (UIntPtr)(uint)count));
            }
        }

        /// <summary>Same as <see cref="Write(byte[], int, int)"/>, with the whole array.</summary>
        /// <exception cref="XmfWebMException">See the other method.</exception>
        public void Write(byte[] data)
        {
            this.Write(data, 0, data?.Length ?? 0);
        }

        /// <summary>
        /// Returns a copy of what a new viewer must receive first, or null if there is no key frame yet. The next thing to send is what is
        /// written after this call.
        /// </summary>
        /// <param name="time">
        /// Time of the key frame, in nanoseconds. It is not 0: all the viewers have the same times.
        /// </param>
        /// <exception cref="XmfWebMException">There was an error before.</exception>
        public byte[] GetStart(out ulong time)
        {
            if (XmfWebMException.Check(Ffi.GetStart(this.handle, out IntPtr data, out UIntPtr size, out time)) == 0)
            {
                return null;
            }

            byte[] start = new byte[checked((int)size)];
            Marshal.Copy(data, start, 0, start.Length);
            return start;
        }

        public void Dispose()
        {
            this.handle.Dispose();
        }
    }
}
