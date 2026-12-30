using Microsoft.Win32.SafeHandles;
using System;
using System.Runtime.InteropServices;

namespace Devolutions.Cadeau
{
    public sealed class XmfRecorderHandle : SafeHandleZeroOrMinusOneIsInvalid
    {
        private XmfRecorderHandle() : base(ownsHandle: true) { }

        protected override bool ReleaseHandle()
        {
            Ffi.Free(this.handle);
            return true;
        }

        internal static class Ffi
        {
            private const string Lib = "xmf";

            [DllImport(Lib, EntryPoint = "XmfRecorder_New")]
            internal static extern XmfRecorderHandle New();

            [DllImport(Lib, EntryPoint = "XmfRecorder_Free")]
            internal static extern void Free(IntPtr ffh);
        }
    }

    /// <summary>Codec of a recording. It also chooses the format of the file.</summary>
    public enum XmfRecorderCodec : uint
    {
        /// <summary>VP8 in WebM. This is the default.</summary>
        Vp8 = 0,

        /// <summary>
        /// VP9 in WebM. For the same quality setting, the picture is better than with VP8, and text stays readable when the
        /// whole screen changes. For this, the recorder can exceed the bitrate for a while. The file is smaller or larger
        /// than with VP8, depending on what the screen shows. VP9 takes more processor time and memory.
        /// </summary>
        Vp9 = 1,

        /// <summary>AV1 in WebM. Not available yet.</summary>
        Av1 = 2,

        /// <summary>H.264 in MP4. Not available yet.</summary>
        H264 = 3,
    }

    /// <summary>What a recording does when the size of the frames changes.</summary>
    public enum XmfRecorderResizeMode : uint
    {
        /// <summary>
        /// The size of the recording stays the same. Larger frames are ignored, and smaller ones replace the top left corner
        /// of the picture. This is the default.
        /// </summary>
        Keep = 0,

        /// <summary>
        /// The recording takes the size of the frames, rounded up to even numbers. Each change adds a key frame. Chromium and
        /// FFmpeg can play such files, but a conversion can scale the whole video to the size of the first frame.
        /// </summary>
        Follow = 1,
    }

    public class XmfRecorder : IDisposable
    {
        private readonly XmfRecorderHandle h;

        private readonly object gate = new();

        private bool disposed;

        private class Ffi
        {
            private const string Lib = "xmf";

            [DllImport(Lib, EntryPoint = "XmfRecorder_Init")]
            [return: MarshalAs(UnmanagedType.U1)]
            public static extern bool Init(XmfRecorderHandle ffh);

            [DllImport(Lib, EntryPoint = "XmfRecorder_Uninit")]
            public static extern void Uninit(XmfRecorderHandle ffh);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetFileName")]
            public static extern void SetFileName(XmfRecorderHandle ffh, [MarshalAs(UnmanagedType.LPStr)] string filename);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetBipBuffer")]
            public static extern void SetBipBuffer(XmfRecorderHandle ffh, IntPtr bb);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetFrameSize")]
            public static extern void SetFrameSize(XmfRecorderHandle ffh, uint frameWidth, uint frameHeight);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetCodec")]
            [return: MarshalAs(UnmanagedType.U1)]
            public static extern bool SetCodec(XmfRecorderHandle ffh, uint codec);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetResizeMode")]
            [return: MarshalAs(UnmanagedType.I1)]
            public static extern bool SetResizeMode(XmfRecorderHandle ffh, uint mode);

            [DllImport(Lib, EntryPoint = "XmfRecorder_GetFrameRate")]
            public static extern uint GetFrameRate(XmfRecorderHandle ffh);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetFrameRate")]
            public static extern void SetFrameRate(XmfRecorderHandle ffh, uint frameRate);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetVideoQuality")]
            public static extern uint SetVideoQuality(XmfRecorderHandle ffh,
                uint videoQuality);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetKeyFrameInterval")]
            public static extern void SetKeyFrameInterval(XmfRecorderHandle ffh, uint interval);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetCuesFirst")]
            public static extern void SetCuesFirst(XmfRecorderHandle ffh, [MarshalAs(UnmanagedType.I1)] bool enabled);

            [DllImport(Lib, EntryPoint = "XmfRecorder_SetCurrentTime")]
            public static extern void SetCurrentTime(XmfRecorderHandle ffh,
                ulong currentTime);

            [DllImport(Lib, EntryPoint = "XmfRecorder_GetCurrentTime")]
            public static extern ulong GetCurrentTime(XmfRecorderHandle ffh);

            [DllImport(Lib, EntryPoint = "XmfRecorder_GetTimeout")]
            public static extern uint GetTimeout(XmfRecorderHandle ffh);

            [DllImport(Lib, EntryPoint = "XmfRecorder_Timeout")]
            public static extern void Timeout(XmfRecorderHandle ffh);

            [DllImport(Lib, EntryPoint = "XmfRecorder_UpdateFrame")]
            public static extern void UpdateFrame(XmfRecorderHandle ffh,
                IntPtr buffer, uint updateX, uint updateY,
                uint updateWidth, uint updateHeight, uint surfaceStep);
        }

        public XmfRecorderHandle Handle => this.h;

        public XmfRecorder()
        {
            this.h = XmfRecorderHandle.Ffi.New() ?? throw new InvalidOperationException("Failed to create XmfRecorderHandle");

            if (this.h.IsInvalid)
            {
                throw new InvalidOperationException("Invalid XmfRecorderHandle");
            }
        }

        private XmfRecorder(XmfRecorderHandle handle)
        {
            this.h = handle;
        }

        public static bool TryCreate(out XmfRecorder recorder)
        {
            recorder = null;

            XmfRecorderHandle handle;

            try
            {
                handle = XmfRecorderHandle.Ffi.New();
            }
            catch
            {
                return false;
            }

            if (handle == null || handle.IsInvalid)
            {
                handle?.Dispose();
                return false;
            }

            recorder = new XmfRecorder(handle);
            return true;
        }

        public void Dispose()
        {
            if (this.disposed)
            {
                return;
            }

            this.disposed = true;

            lock (this.gate)
            {
                try
                {
                    if (!this.h.IsInvalid)
                    {
                        Ffi.Uninit(this.h);
                    }
                }
                catch
                {
                    // miam
                }
            }

            this.h.Dispose();
            GC.SuppressFinalize(this);
        }

        public bool Init() => Call(Ffi.Init);

        public void Uninit() => Call(Ffi.Uninit);

        public void SetFileName(string filename) => Call(h => Ffi.SetFileName(h, filename));

        [Obsolete("Use SetBipBuffer with XmfBipBuffer instead")]
        public void SetBipBuffer(IntPtr bb) => Call(h => Ffi.SetBipBuffer(h, bb));

        public void SetBipBuffer(XmfBipBuffer bb) => Call(h => Ffi.SetBipBuffer(h, bb.Handle.DangerousGetHandle()));

        /// <summary>
        /// Changes the size of the frames that <see cref="UpdateFrame"/> receives. It can change during a recording: see
        /// <see cref="SetResizeMode"/>.
        /// </summary>
        public void SetFrameSize(uint frameWidth, uint frameHeight) => Call(h => Ffi.SetFrameSize(h, frameWidth, frameHeight));

        /// <summary>
        /// Changes what the next recording does when the size of the frames changes. A recording in progress keeps its own mode.
        /// </summary>
        /// <remarks>
        /// With <see cref="XmfRecorderResizeMode.Follow"/>, each new size costs a key frame, which takes more time and space than
        /// other frames. While the user drags the border of a window, wait until its size is stable for a moment.
        /// </remarks>
        /// <returns>False if the native library does not have this mode. The current one then stays.</returns>
        public bool SetResizeMode(XmfRecorderResizeMode mode) => Call(h => Ffi.SetResizeMode(h, (uint)mode));

        /// <summary>
        /// Changes the codec of the next recording. A recording in progress keeps its own. With VP9, prefer an even width and
        /// height: some hardware decoders refuse odd sizes, and players then use more processor time, or cannot play the file.
        /// </summary>
        /// <returns>False if the native library cannot record with this codec. The current one then stays.</returns>
        public bool SetCodec(XmfRecorderCodec codec) => Call(h => Ffi.SetCodec(h, (uint)codec));

        public uint GetFrameRate() => Call(Ffi.GetFrameRate);


        public void SetFrameRate(uint frameRate) => Call(h => Ffi.SetFrameRate(h, frameRate));

        public void SetVideoQuality(uint videoQuality) => Call(h => Ffi.SetVideoQuality(h, videoQuality));

        /// <summary>
        /// Changes the longest time between key frames, for the next recording. A shorter time makes seeking faster, and the
        /// file larger.
        /// </summary>
        /// <param name="interval">Time in milliseconds. 0 is the default, which depends on the number of frames.</param>
        public void SetKeyFrameInterval(uint interval) => Call(h => Ffi.SetKeyFrameInterval(h, interval));

        /// <summary>
        /// Chooses whether the next file has the index of its key frames at the start, instead of the end. Players can then seek
        /// as soon as they have the start of the file, for instance over HTTP. The file has 32 KB more.
        /// </summary>
        /// <param name="enabled">The default is false. This has no effect with a buffer.</param>
        /// <remarks>Use it with <see cref="SetKeyFrameInterval"/>, since a player can only seek to key frames.</remarks>
        public void SetCuesFirst(bool enabled) => Call(h => Ffi.SetCuesFirst(h, enabled));

        public void SetCurrentTime(ulong currentTime) => Call(h => Ffi.SetCurrentTime(h, currentTime));

        public ulong GetCurrentTime() => Call(Ffi.GetCurrentTime);

        public uint GetTimeout() => Call(Ffi.GetTimeout);

        public void Timeout() => Call(Ffi.Timeout);

        public void UpdateFrame(IntPtr buffer, uint updateX, uint updateY,
                uint updateWidth, uint updateHeight, uint surfaceStep) => 
            Call(h => Ffi.UpdateFrame(h, buffer, updateX, updateY, updateWidth, updateHeight, surfaceStep));

        private T Call<T>(Func<XmfRecorderHandle, T> func)
        {
            this.CheckDisposed();

            lock (this.gate)
            {
                return func(this.h);
            }
        }

        private void Call(Action<XmfRecorderHandle> action)
        {
            this.CheckDisposed();

            lock (this.gate)
            {
                action(this.h);
            }
        }

        private void CheckDisposed()
        {
            if (this.disposed)
            {
                throw new ObjectDisposedException(nameof(XmfRecorder));
            }
        }
    }
}
