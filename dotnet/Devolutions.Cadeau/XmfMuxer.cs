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

        /// <summary>
        /// Also copies what only Matroska files have, such as H.264 video, any subtitles and attached files. The copy of a Matroska
        /// file is then one too, so its name should end with ".mkv". This changes nothing for a WebM file.
        /// </summary>
        KeepMatroska = 4,
    }

    /// <summary>Repairs MP4 recordings.</summary>
    public static class XmfMp4
    {
        private static class ffi
        {
            [DllImport("xmf", EntryPoint = "XmfMp4_Remux")]
            public static extern int Remux([MarshalAs(UnmanagedType.LPStr)] string inputPath, [MarshalAs(UnmanagedType.LPStr)] string outputPath);
        }

        /// <summary>
        /// Copies an MP4 recording, which may not have been finished, to a new file with its index at the start. Players can then
        /// seek as soon as they have the start of the file. The copy of a file of another program has all its tracks, with any
        /// codec, and its chapters, tags and dates. Encrypted files cannot be copied.
        /// </summary>
        /// <returns>
        /// 0, or -1001 if a file cannot be opened, -1002 if the input is invalid or has no frame, -1003 if the output cannot be
        /// written, or 1 for another error.
        /// </returns>
        public static int Remux(string inputPath, string outputPath)
        {
            return ffi.Remux(inputPath, outputPath);
        }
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
