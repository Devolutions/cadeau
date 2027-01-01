using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

namespace Devolutions.Cadeau
{
    /// <summary>How <see cref="XmfMp4Editor.Copy"/> organizes a file.</summary>
    public enum XmfMp4Layout : uint
    {
        /// <summary>The index is at the start: players can begin before they have the whole file.</summary>
        IndexFirst = 1,

        /// <summary>The index is at the end.</summary>
        IndexLast = 2,

        /// <summary>Each fragment has its own index, as in a live stream. This is for Media Source Extensions in a browser.</summary>
        Fragments = 3,
    }

    /// <summary>Kind of file that <see cref="XmfMp4Editor.ConvertContainer"/> makes.</summary>
    public enum XmfMp4Container : uint
    {
        /// <summary>WebM, which can only have VP8, VP9, AV1, Opus and Vorbis, and WebVTT for the texts.</summary>
        WebM = 1,

        /// <summary>Matroska (.mkv).</summary>
        Matroska = 2,

        /// <summary>MP4.</summary>
        Mp4 = 3,
    }

    /// <summary>
    /// Copies, cuts, joins and splits MP4 files, and QuickTime ones (.mov). The files can come from any program. All their tracks are
    /// copied with any codec, and with their names, languages, chapters and tags. The frames are not encoded again: this is fast, and
    /// loses no quality. The copies of encrypted files need the same keys, and only <see cref="ConvertContainer"/> refuses them:
    /// <see cref="XmfMp4Encryption"/> encrypts and decrypts. Times are in nanoseconds. An output cannot be one of the inputs. It is not
    /// touched when an input is invalid. After another error, it can be incomplete.
    /// </summary>
    public static class XmfMp4Editor
    {
        private static class Ffi
        {
            private const string Lib = "xmf";

            [DllImport(Lib, EntryPoint = "XmfMp4_CopyFile")]
            public static extern int CopyFile(byte[] inputPath, byte[] outputPath, uint layout, ulong fragmentDuration, uint[] tracks, uint trackCount);

            [DllImport(Lib, EntryPoint = "XmfMp4_CutFile")]
            public static extern int CutFile(byte[] inputPath, byte[] outputPath, ulong start, ulong end, uint flags, out ulong realStart);

            [DllImport(Lib, EntryPoint = "XmfMp4_JoinFiles")]
            public static extern int JoinFiles(IntPtr[] inputPaths, uint count, byte[] outputPath, [Out] ulong[] starts, out uint failedInput);

            [DllImport(Lib, EntryPoint = "XmfMp4_SplitFile")]
            public static extern int SplitFile(byte[] inputPath, byte[] outputPath, ulong maxDuration, ulong maxSize);

            [DllImport(Lib, EntryPoint = "XmfMp4_ConvertContainer")]
            public static extern int ConvertContainer(byte[] inputPath, byte[] outputPath, uint container, uint flags, out uint leftOut);

            [DllImport(Lib, EntryPoint = "XmfMp4_WriteSegments")]
            public static extern int WriteSegments(byte[] inputPath, byte[] folderPath, ulong minDuration, uint flags, out uint leftOut);
        }

        private const uint CutExact = 1;

        private const uint ConvertLeaveOutTracks = 1;

        /// <summary>Copies a file, or some of its tracks.</summary>
        /// <param name="tracks">Numbers of the tracks to copy, as "cadeau info" shows them, or null for all of them.</param>
        /// <param name="fragmentDuration">
        /// Shortest duration of a fragment, for <see cref="XmfMp4Layout.Fragments"/>. They start with a key frame, so they can last longer.
        /// With 0, each key frame starts one.
        /// </param>
        /// <exception cref="XmfWebMException">
        /// A file cannot be used, or there is <see cref="XmfWebMError.Nothing"/> in these tracks.
        /// </exception>
        public static void Copy(string inputPath, string outputPath, XmfMp4Layout layout = XmfMp4Layout.IndexFirst, uint[] tracks = null, ulong fragmentDuration = 0)
        {
            byte[] input = ToUtf8(inputPath, nameof(inputPath));
            byte[] output = ToUtf8(outputPath, nameof(outputPath));
            if (tracks != null && tracks.Length == 0)
            {
                // This has another meaning for the native function.
                throw new XmfWebMException(XmfWebMError.Nothing);
            }

            XmfWebMException.Check(Ffi.CopyFile(input, output, (uint)layout, fragmentDuration, tracks, (uint)(tracks?.Length ?? 0)));
        }

        /// <summary>
        /// Copies what is between two times. The copy has more than that: the frames from the key frame on, which are needed to show the next
        /// ones, and up to 100 ms of sound before the start, which the decoder needs. Do not use this method to hide something.
        /// </summary>
        /// <param name="end">0 for the end of the file.</param>
        /// <param name="exact">
        /// By default, the copy starts at the key frame of the video at or before the start. With true, it starts at the time that is
        /// asked, and tells players not to show the frames before. FFmpeg and Chromium
        /// follow this. Media Foundation, in Windows, does not, and starts at the key frame.
        /// </param>
        /// <returns>Time of the input at which the copy starts.</returns>
        /// <exception cref="XmfWebMException">
        /// A file cannot be used, or there is <see cref="XmfWebMError.Nothing"/> between the times.
        /// </exception>
        public static ulong Cut(string inputPath, string outputPath, ulong start, ulong end = 0, bool exact = false)
        {
            byte[] input = ToUtf8(inputPath, nameof(inputPath));
            byte[] output = ToUtf8(outputPath, nameof(outputPath));
            XmfWebMException.Check(Ffi.CutFile(input, output, start, end, exact ? CutExact : 0, out ulong realStart));
            return realStart;
        }

        /// <summary>
        /// Copies several files to one, one after the other. Tracks of the same kind follow each other, first those that have the same
        /// language. The others are added, and start later. The video must have the same codec everywhere, and the sound the same
        /// codec and settings. The size of the video can change, but not all players support this. Tags and covers are those of the first file.
        /// When nothing comes for more than a second at the start of a file, this time is left out, except in the first file.
        /// </summary>
        /// <returns>Time of the output at which each file starts.</returns>
        /// <exception cref="XmfWebMJoinException">A file cannot be used, or cannot follow the previous ones.</exception>
        public static ulong[] Join(IReadOnlyList<string> inputPaths, string outputPath)
        {
            if (inputPaths == null)
            {
                throw new ArgumentNullException(nameof(inputPaths));
            }

            byte[] output = ToUtf8(outputPath, nameof(outputPath));
            ulong[] starts = new ulong[inputPaths.Count];
            IntPtr[] inputs = new IntPtr[inputPaths.Count];
            try
            {
                for (int index = 0; index < inputs.Length; index++)
                {
                    byte[] path = ToUtf8(inputPaths[index], nameof(inputPaths));
                    inputs[index] = Marshal.AllocHGlobal(path.Length);
                    Marshal.Copy(path, 0, inputs[index], path.Length);
                }

                int result = Ffi.JoinFiles(inputs, (uint)inputs.Length, output, starts, out uint failedInput);
                if (result < 0)
                {
                    int? index = failedInput < inputs.Length ? (int)failedInput : (int?)null;
                    throw new XmfWebMJoinException((XmfWebMError)result, index);
                }

                return starts;
            }
            finally
            {
                foreach (IntPtr input in inputs)
                {
                    Marshal.FreeHGlobal(input);
                }
            }
        }

        /// <summary>
        /// Copies a file to several ones, which start at key frames of the video. They are as long as the limits allow. One only goes over a
        /// limit when there is no key frame before. One of the limits is necessary.
        /// </summary>
        /// <param name="outputPath">
        /// Name of the files, where a number is added: "a.mp4" gives "a-1.mp4", "a-2.mp4" and so on. Files that exist are replaced.
        /// </param>
        /// <param name="maxDuration">Longest duration, or 0 for no limit.</param>
        /// <param name="maxSize">Largest size in bytes, or 0 for no limit.</param>
        /// <returns>Number of files.</returns>
        /// <exception cref="XmfWebMException">A file cannot be used, or there is no limit.</exception>
        public static int Split(string inputPath, string outputPath, ulong maxDuration, ulong maxSize = 0)
        {
            byte[] input = ToUtf8(inputPath, nameof(inputPath));
            byte[] output = ToUtf8(outputPath, nameof(outputPath));
            return XmfWebMException.Check(Ffi.SplitFile(input, output, maxDuration, maxSize));
        }

        /// <summary>
        /// Copies an MP4 file to a WebM or Matroska one, or a file of these two kinds to an MP4 one. Languages, names, chapters, tags,
        /// colors and the events of a recording are kept. Subtitles in SRT become timed text in an MP4 file, and the other way around, or
        /// WebVTT in a WebM file. Other subtitles are left out. The covers of an MP4 file are attached to the Matroska one, and the pictures
        /// that are attached to a Matroska file become covers. Other attached files are left out. WebM files have neither. <see cref="XmfWebMEditor.ConvertFromMatroska"/> copies a Matroska file to a WebM one.
        /// </summary>
        /// <param name="leaveOutTracks">Leaves out the video and audio tracks that the output cannot have, instead of failing.</param>
        /// <returns>Number of tracks that were left out.</returns>
        /// <exception cref="XmfWebMConvertException">
        /// A file cannot be used, the output cannot have a <see cref="XmfWebMError.Track"/>, or there is
        /// <see cref="XmfWebMError.Nothing"/> left. The output is not touched in the last two cases.
        /// </exception>
        public static int ConvertContainer(string inputPath, string outputPath, XmfMp4Container container, bool leaveOutTracks = false)
        {
            byte[] input = ToUtf8(inputPath, nameof(inputPath));
            byte[] output = ToUtf8(outputPath, nameof(outputPath));
            uint flags = leaveOutTracks ? ConvertLeaveOutTracks : 0;
            int result = Ffi.ConvertContainer(input, output, (uint)container, flags, out uint leftOut);
            if (result < 0)
            {
                throw new XmfWebMConvertException((XmfWebMError)result, (int)leftOut);
            }

            return (int)leftOut;
        }

        /// <summary>
        /// Writes an MP4, Matroska or WebM file as many small ones for HLS and DASH, which any web server can send. Players then only load
        /// what they play. Give the address of "main.m3u8" to HLS players, and that of "manifest.mpd" to DASH ones. An encrypted MP4 file
        /// stays so, and only has the manifest of DASH, since HLS needs the address of the key. Its subtitles are left out.
        /// </summary>
        /// <param name="folderPath">
        /// Folder of the files, which is created if it does not exist. Files with the same names are replaced, and others stay.
        /// </param>
        /// <param name="minDuration">
        /// Shortest duration of a segment, or 0 for 4 seconds. Each one starts at a key frame of the video, and can be longer.
        /// </param>
        /// <param name="leaveOutTracks">Leaves out the video and audio tracks that an MP4 file cannot have, instead of failing.</param>
        /// <returns>Number of tracks that were left out.</returns>
        /// <exception cref="XmfWebMConvertException">
        /// A file cannot be used, an MP4 file cannot have a <see cref="XmfWebMError.Track"/>, or there is
        /// <see cref="XmfWebMError.Nothing"/> to copy. The files that were made before the error stay.
        /// </exception>
        public static int WriteSegments(string inputPath, string folderPath, ulong minDuration = 0, bool leaveOutTracks = false)
        {
            byte[] input = ToUtf8(inputPath, nameof(inputPath));
            byte[] folder = ToUtf8(folderPath, nameof(folderPath));
            uint flags = leaveOutTracks ? ConvertLeaveOutTracks : 0;
            int result = Ffi.WriteSegments(input, folder, minDuration, flags, out uint leftOut);
            if (result < 0)
            {
                throw new XmfWebMConvertException((XmfWebMError)result, (int)leftOut);
            }

            return (int)leftOut;
        }

        private static byte[] ToUtf8(string path, string name)
        {
            return path == null ? throw new ArgumentNullException(name) : Encoding.UTF8.GetBytes(path + "\0");
        }
    }
}
