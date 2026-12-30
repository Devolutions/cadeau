using System;
using System.Runtime.InteropServices;

namespace Devolutions.Cadeau
{
    /// <summary>Options to remux a WebM file.</summary>
    [Flags]
    public enum XmfRemuxOptions : uint
    {
        None = 0,

        /// <summary>
        /// Puts the index of the key frames before the frames. Players can then seek as soon as they have the start of the file.
        /// </summary>
        CuesFirst = 1,

        /// <summary>
        /// Copies all the video and audio tracks, and all their settings such as the display size and the language.
        /// </summary>
        KeepAll = 2,
    }

    public class XmfMuxer
    {
        private IntPtr muxerHandle;

        private static class ffi
        {
            [DllImport("xmf", EntryPoint = "XmfWebMMuxer_New")]
            public static extern IntPtr New();

            [DllImport("xmf", EntryPoint = "XmfWebMMuxer_Remux")]
            public static extern int Remux(IntPtr muxer, [MarshalAs(UnmanagedType.LPStr)] string inputPath, [MarshalAs(UnmanagedType.LPStr)] string outputPath);

            [DllImport("xmf", EntryPoint = "XmfWebMMuxer_RemuxEx")]
            public static extern int RemuxEx(IntPtr muxer, [MarshalAs(UnmanagedType.LPStr)] string inputPath, [MarshalAs(UnmanagedType.LPStr)] string outputPath, uint flags);

            [DllImport("xmf", EntryPoint = "XmfWebMMuxer_Free")]
            public static extern void Free(IntPtr muxer);
        }

        public IntPtr Handle => muxerHandle;

        public XmfMuxer()
        {
            muxerHandle = ffi.New();
        }

        ~XmfMuxer()
        {
            ffi.Free(muxerHandle);
        }

        public int Remux(string inputPath, string outputPath)
        {
            return ffi.Remux(muxerHandle, inputPath, outputPath);
        }

        public int Remux(string inputPath, string outputPath, XmfRemuxOptions options)
        {
            return ffi.RemuxEx(muxerHandle, inputPath, outputPath, (uint)options);
        }

        public void Cleanup()
        {
            ffi.Free(muxerHandle);
        }
    }
}
