using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

namespace Devolutions.Cadeau
{
    /// <summary>Checks WebM recordings, and repairs them.</summary>
    public static class XmfWebMRepair
    {
        /// <summary>Most problems that are returned.</summary>
        private const int Capacity = 1000;

        private const uint CheckPictures = 1;

        private const uint LeaveOutDamagedPictures = 2;

        private static class Ffi
        {
            private const string Lib = "xmf";

            [DllImport(Lib, EntryPoint = "XmfWebM_CheckFile")]
            public static extern int CheckFile(byte[] path, uint flags, [Out] XmfWebMProblem[] problems, uint capacity);

            [DllImport(Lib, EntryPoint = "XmfWebM_RepairFile")]
            public static extern int RepairFile(byte[] inputPath, byte[] outputPath, byte[] headerPath, uint flags, [Out] XmfWebMProblem[] problems, uint capacity);
        }

        /// <summary>
        /// Finds what is wrong in a file, without changing it. A long time between two pictures is not a problem: it is how a still
        /// screen is recorded. The frames of a track that is compressed are not checked. An encrypted file does not need its key:
        /// everything but the frames themselves is checked.
        /// </summary>
        /// <param name="checkPictures">
        /// Also decodes the pictures. This takes much longer. Most changes in a picture of VP8 are not found: it can look wrong
        /// without an error.
        /// </param>
        /// <exception cref="XmfWebMException">
        /// The file cannot be read. <see cref="XmfWebMError.InvalidFile"/> means that nothing in it looks like a recording.
        /// </exception>
        public static XmfWebMReport Check(string path, bool checkPictures = false)
        {
            byte[] input = ToUtf8(path, nameof(path));
            XmfWebMProblem[] problems = new XmfWebMProblem[Capacity];
            return new XmfWebMReport(problems, Ffi.CheckFile(input, checkPictures ? CheckPictures : 0, problems, Capacity));
        }

        /// <summary>
        /// Copies what can be read to a new file, which has an index. After a damaged part, the copy goes on at the next place that
        /// makes sense, which is usually the next key frame. The frame before that part is left out, since it can be damaged too, and
        /// so are the pictures that cannot be decoded. Times do not change, except those that are wrong. The input is never changed.
        /// Frames that are encrypted are copied as they are.
        /// </summary>
        /// <param name="outputPath">It cannot be one of the other files. After an error, it can be incomplete.</param>
        /// <param name="headerPath">
        /// Another recording, made with the same settings, in case the header of this one is lost. It can be null.
        /// Only its tracks are used. The codec and the size of the picture are checked, but not everything can be: with other
        /// settings, the copy can be wrong. For an encrypted file, it must have the same key. This cannot be checked, nor the codec.
        /// </param>
        /// <param name="checkPictures">Same as for <see cref="Check"/>.</param>
        /// <returns>What is wrong in the input.</returns>
        /// <exception cref="XmfWebMException">
        /// A file cannot be used. <see cref="XmfWebMError.InvalidFile"/> means that nothing in the input looks like a recording, or
        /// that its header cannot be read and that there is no other one, <see cref="XmfWebMError.Nothing"/> that no frame can be
        /// saved, and <see cref="XmfWebMError.DifferentVideo"/>, <see cref="XmfWebMError.DifferentAudio"/> or
        /// <see cref="XmfWebMError.DifferentKey"/> that the other recording has other settings or another key.
        /// </exception>
        public static XmfWebMReport Repair(string inputPath, string outputPath, string headerPath = null, bool checkPictures = false)
        {
            return Repair(inputPath, outputPath, headerPath, checkPictures ? CheckPictures : 0);
        }

        /// <summary>
        /// Same as <see cref="Repair(string, string, string, bool)"/>, with pictures that are checked, and without those that are
        /// damaged and those after them, up to the next key frame. The previous picture stays during that time, which is the
        /// duration of <see cref="XmfWebMProblemKind.InvalidPicture"/>. This can be long: the recorder makes a key frame each
        /// 5 seconds at most, and later when the screen is still. With VP8, most damaged pictures are not found, so the copy can
        /// still have some that look wrong.
        /// </summary>
        public static XmfWebMReport RepairWithoutDamagedPictures(string inputPath, string outputPath, string headerPath = null)
        {
            return Repair(inputPath, outputPath, headerPath, CheckPictures | LeaveOutDamagedPictures);
        }

        private static XmfWebMReport Repair(string inputPath, string outputPath, string headerPath, uint flags)
        {
            byte[] input = ToUtf8(inputPath, nameof(inputPath));
            byte[] output = ToUtf8(outputPath, nameof(outputPath));
            byte[] header = headerPath == null ? null : ToUtf8(headerPath, nameof(headerPath));
            XmfWebMProblem[] problems = new XmfWebMProblem[Capacity];
            return new XmfWebMReport(problems, Ffi.RepairFile(input, output, header, flags, problems, Capacity));
        }

        private static byte[] ToUtf8(string path, string name)
        {
            return path == null ? throw new ArgumentNullException(name) : Encoding.UTF8.GetBytes(path + "\0");
        }
    }

    /// <summary>What is wrong in a file. More values can come later.</summary>
    public enum XmfWebMProblemKind : uint
    {
        /// <summary>There is no duration and no index. This is normal for a live recording, and for one that was interrupted.</summary>
        Unfinished = 1,

        /// <summary>The end is missing.</summary>
        Truncated = 2,

        /// <summary>There is no index. Players can be slow to seek.</summary>
        NoIndex = 3,

        /// <summary>The index does not lead to the right frames.</summary>
        WrongIndex = 4,

        /// <summary>
        /// The header cannot be read, or not completely. If <see cref="XmfWebMRepair.Repair"/> needs another one, the other
        /// problems are not known yet.
        /// </summary>
        DamagedHeader = 5,

        /// <summary>A part cannot be read. When its size is 0, only a size in the file is wrong, and nothing is lost.</summary>
        DamagedData = 6,

        /// <summary>Pictures cannot be decoded, since what they need is lost.</summary>
        MissingKeyFrame = 7,

        /// <summary>Times go back, or are wrong. The duration tells by how much.</summary>
        WrongTime = 8,

        /// <summary>Another recording starts, or the time starts again. The rest is not read.</summary>
        AnotherRecording = 9,

        /// <summary>There is no sound for more than half a second. Some players stop there.</summary>
        SoundGap = 10,

        /// <summary>Pictures are damaged. This is only found when they are checked.</summary>
        InvalidPicture = 11,

        /// <summary>There is something after the end. Players ignore it.</summary>
        ExtraBytes = 12,
    }

    /// <summary>Something wrong at a place of a file.</summary>
    [StructLayout(LayoutKind.Sequential)]
    public struct XmfWebMProblem
    {
        public XmfWebMProblemKind Kind;

        private readonly uint reserved;

        /// <summary>Position in the file.</summary>
        public ulong Offset;

        /// <summary>How many bytes it is about, or 0 if it is only a place.</summary>
        public ulong Size;

        /// <summary>Time in the recording, in nanoseconds.</summary>
        public ulong Time;

        /// <summary>How long it lasts, in nanoseconds, or 0 if this is not known.</summary>
        public ulong Duration;
    }

    /// <summary>What is wrong in a file.</summary>
    public class XmfWebMReport
    {
        /// <summary>The first 1000 problems, in the order of the file.</summary>
        public IReadOnlyList<XmfWebMProblem> Problems { get; }

        /// <summary>Number of problems. 0 means that nothing is wrong.</summary>
        public int Count { get; }

        internal XmfWebMReport(XmfWebMProblem[] problems, int result)
        {
            this.Count = XmfWebMException.Check(result);
            Array.Resize(ref problems, Math.Min(problems.Length, this.Count));
            this.Problems = problems;
        }
    }
}
