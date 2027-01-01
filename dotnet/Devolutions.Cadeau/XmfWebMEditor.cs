using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

namespace Devolutions.Cadeau
{
    /// <summary>
    /// Cuts, joins, splits and converts WebM files. The frames are copied, and not encoded again: this is fast, and loses no quality.
    /// Video, sound, text tracks, chapters and tags are kept. Times are in nanoseconds. An output cannot be one of the inputs.
    /// After an error, it can be incomplete.
    /// When the name of the output ends with ".mkv", ".mka", ".mks" or ".mk3d", the copy of a Matroska file is one too, with all
    /// its tracks, attached files and lists of chapters. Otherwise it only has what WebM allows: see <see cref="GetLosses"/>.
    /// Encrypted files do not need their key: the copy has the same frames, which need the same key. If their packets of sound do
    /// not all last the same, the sound can end a little too early or too late.
    /// </summary>
    public static class XmfWebMEditor
    {
        private static class Ffi
        {
            private const string Lib = "xmf";

            [DllImport(Lib, EntryPoint = "XmfWebM_CutFile")]
            public static extern int CutFile(byte[] inputPath, byte[] outputPath, ulong start, ulong end, out ulong realStart);

            [DllImport(Lib, EntryPoint = "XmfWebM_JoinFiles")]
            public static extern int JoinFiles(IntPtr[] inputPaths, uint count, byte[] outputPath, [Out] ulong[] starts, out uint failedInput);

            [DllImport(Lib, EntryPoint = "XmfWebM_SplitFile")]
            public static extern int SplitFile(byte[] inputPath, byte[] outputPath, ulong maxDuration, ulong maxSize);

            [DllImport(Lib, EntryPoint = "XmfWebM_ConvertContainer")]
            public static extern int ConvertContainer(byte[] inputPath, byte[] outputPath, uint container, uint flags, out uint leftOut);

            [DllImport(Lib, EntryPoint = "XmfWebM_GetLosses")]
            public static extern int GetLosses(byte[] inputPath, byte[] outputPath, out uint losses);

            [DllImport(Lib, EntryPoint = "XmfWebM_GetTrackExtension")]
            public static extern int GetTrackExtension(byte[] inputPath, uint track, byte[] extension, uint capacity);

            [DllImport(Lib, EntryPoint = "XmfWebM_ExtractTrack")]
            public static extern int ExtractTrack(byte[] inputPath, uint track, byte[] outputPath);
        }

        private const uint ContainerWebM = 1;

        private const uint ConvertLeaveOutTracks = 1;

        /// <summary>
        /// Copies what is between two times. The copy starts at the key frame at or before the start, or at the start of the file
        /// if there is none. When the picture is still for more than 10 seconds before the start, the copy starts less than a second
        /// before it instead. The sound just before is also in the file, since the decoder needs it, but players do not play it: do
        /// not use this method to hide something.
        /// </summary>
        /// <param name="end">0 for the end of the file.</param>
        /// <returns>Time of the input at which the copy starts.</returns>
        /// <exception cref="XmfWebMException">
        /// A file cannot be used, or there is <see cref="XmfWebMError.Nothing"/> between the times.
        /// </exception>
        public static ulong Cut(string inputPath, string outputPath, ulong start, ulong end = 0)
        {
            byte[] input = ToUtf8(inputPath, nameof(inputPath));
            byte[] output = ToUtf8(outputPath, nameof(outputPath));
            XmfWebMException.Check(Ffi.CutFile(input, output, start, end, out ulong realStart));
            return realStart;
        }

        /// <summary>
        /// Copies several files to one, one after the other. They must have the same video codec, depth, format and colors. The size
        /// can change, unless there is a display size. Opus sound can be mono or stereo, and silence fills what is missing. Other
        /// sound codecs must be the same everywhere.
        /// Encrypted files must all have the same key ID. There is no silence for them, since it would not be encrypted: the sound
        /// can have holes, and either all the files must have sound, or none.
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
        /// Copies a file to several ones, which start at key frames. They are as long as the limits allow. One only goes over a limit
        /// when it has a single key frame. One of the limits is necessary.
        /// </summary>
        /// <param name="outputPath">
        /// Name of the files, where a number is added: "a.webm" gives "a-1.webm", "a-2.webm" and so on. Files that exist are replaced.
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
        /// Copies a Matroska file (.mkv) to a WebM file, without encoding it again. The video must be in VP8, VP9 or AV1, and the
        /// sound in Opus or Vorbis. SRT subtitles become WebVTT ones: they keep their times, and bold, italic and underlined text,
        /// but not their colors and positions. WebVTT ones only lose their styles. Other subtitles and attachments are left
        /// out. The frames can be compressed with zlib.
        /// </summary>
        /// <param name="leaveOutTracks">Leaves out the video and audio tracks that have other codecs, instead of failing.</param>
        /// <returns>Number of tracks that were left out.</returns>
        /// <exception cref="XmfWebMConvertException">
        /// A file cannot be used, a <see cref="XmfWebMError.Track"/> has another codec, or there is
        /// <see cref="XmfWebMError.Nothing"/> left. The output is not touched in the last two cases.
        /// </exception>
        public static int ConvertFromMatroska(string inputPath, string outputPath, bool leaveOutTracks = false)
        {
            byte[] input = ToUtf8(inputPath, nameof(inputPath));
            byte[] output = ToUtf8(outputPath, nameof(outputPath));
            uint flags = leaveOutTracks ? ConvertLeaveOutTracks : 0;
            int result = Ffi.ConvertContainer(input, output, ContainerWebM, flags, out uint leftOut);
            if (result < 0)
            {
                throw new XmfWebMConvertException((XmfWebMError)result, (int)leftOut);
            }

            return (int)leftOut;
        }

        /// <summary>
        /// Tells what a copy of this file would not have, before making it with a method of this class, or one that repairs or
        /// shortens a file. There is no loss when the name of the output ends with ".mkv", ".mka", ".mks" or ".mk3d". Otherwise, WebM
        /// cannot have sound in other codecs than Opus and Vorbis, video in other ones than VP8, VP9 and AV1, other texts than WebVTT,
        /// some of the chapters, and attached files. <see cref="ConvertFromMatroska"/> does better: it keeps SRT subtitles.
        /// </summary>
        /// <param name="outputPath">Only its name is used.</param>
        /// <returns>
        /// The same values as for a converter. <see cref="XmfConverterLosses.OtherVideo"/> is here any video that is left out.
        /// </returns>
        /// <exception cref="XmfWebMException">The input cannot be read.</exception>
        public static XmfConverterLosses GetLosses(string inputPath, string outputPath)
        {
            byte[] input = ToUtf8(inputPath, nameof(inputPath));
            byte[] output = ToUtf8(outputPath, nameof(outputPath));
            XmfWebMException.Check(Ffi.GetLosses(input, output, out uint losses));
            return (XmfConverterLosses)losses;
        }

        /// <summary>Tells in which kind of file <see cref="ExtractTrack"/> saves a track.</summary>
        /// <param name="track">
        /// Number of the track among all those of the file, from 1. It can be different from the one of <see cref="XmfWebMReader"/>, which does
        /// not have the tracks that it cannot read.
        /// </param>
        /// <returns>
        /// The usual end of the name of such a file, such as "h264", "ivf" or "srt", or null if the track cannot be saved alone: Opus and Vorbis
        /// sound, subtitles that are pictures, and encrypted tracks, for example.
        /// </returns>
        /// <exception cref="XmfWebMException"><see cref="XmfWebMError.Nothing"/> means that the file has fewer tracks.</exception>
        public static string GetTrackExtension(string inputPath, uint track)
        {
            byte[] extension = new byte[16];
            byte[] input = ToUtf8(inputPath, nameof(inputPath));
            XmfWebMException.Check(Ffi.GetTrackExtension(input, track, extension, (uint)extension.Length));
            int length = Array.IndexOf(extension, (byte)0);
            return length == 0 ? null : Encoding.UTF8.GetString(extension, 0, length);
        }

        /// <summary>
        /// Saves one track alone, in the usual file format of its codec, without decoding it. Most of these formats have no times: pauses in the
        /// track, and its delay, are lost. IVF files and subtitles keep them. To save an attached file, see
        /// <see cref="XmfWebMReader.ReadAttachment(int, ulong, byte[])"/>.
        /// </summary>
        /// <param name="track">The one of <see cref="GetTrackExtension"/>.</param>
        /// <exception cref="XmfWebMException">
        /// <see cref="XmfWebMError.Track"/> means that there is no such track, or that it cannot be saved alone. The output is not touched then.
        /// </exception>
        public static void ExtractTrack(string inputPath, uint track, string outputPath)
        {
            byte[] input = ToUtf8(inputPath, nameof(inputPath));
            byte[] output = ToUtf8(outputPath, nameof(outputPath));
            XmfWebMException.Check(Ffi.ExtractTrack(input, track, output));
        }

        private static byte[] ToUtf8(string path, string name)
        {
            return path == null ? throw new ArgumentNullException(name) : Encoding.UTF8.GetBytes(path + "\0");
        }
    }

    public class XmfWebMConvertException : XmfWebMException
    {
        /// <summary>Number of tracks that would be left out, when the error is <see cref="XmfWebMError.Track"/>.</summary>
        public int LeftOutTracks { get; }

        public XmfWebMConvertException(XmfWebMError error, int leftOutTracks)
            : base(error)
        {
            this.LeftOutTracks = leftOutTracks;
        }
    }

    public class XmfWebMJoinException : XmfWebMException
    {
        /// <summary>Index of the file that has the error, or null if it is not about one of them.</summary>
        public int? InputIndex { get; }

        public XmfWebMJoinException(XmfWebMError error, int? inputIndex)
            : base(error)
        {
            this.InputIndex = inputIndex;
        }
    }
}
