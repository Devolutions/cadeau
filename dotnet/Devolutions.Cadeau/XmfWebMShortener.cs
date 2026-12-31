using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

namespace Devolutions.Cadeau
{
    /// <summary>Copies WebM recordings without the time where nothing happens. Times are in nanoseconds.</summary>
    public static class XmfWebMShortener
    {
        /// <summary>More than the parts of a day with pauses of 2 seconds.</summary>
        private const int Capacity = 50000;

        private const uint QuietSound = 1;

        private static class Ffi
        {
            private const string Lib = "xmf";

            [DllImport(Lib, EntryPoint = "XmfWebM_ShortenFile")]
            public static extern int ShortenFile(byte[] inputPath, byte[] outputPath, ulong maxPause, uint flags, [Out] XmfWebMPart[] removed, uint capacity);
        }

        /// <summary>
        /// Copies a file without the time where nothing happens. The frames are copied, and not encoded again. A part is still when
        /// the picture does not change, there is no sound, no event happens and no text starts or ends. When it is longer than
        /// <paramref name="maxPause"/>, only that much of it stays. What changes is never left out, and the sound stays together
        /// with the picture. Texts and chapters move too.
        /// </summary>
        /// <remarks>
        /// The pictures of the silent parts are decoded and compared, which takes time. Very faint changes, of about 6 levels of
        /// 255, are not seen. This is also true for a slow fade: it stays, but each step of about 6 levels takes
        /// <paramref name="maxPause"/> at most.
        /// </remarks>
        /// <param name="outputPath">It cannot be the input. After an error, it can be incomplete.</param>
        /// <param name="maxPause">Longest still part of the copy. Less than 100 ms is the same as 100 ms, and 0 is not valid.</param>
        /// <param name="quietSound">
        /// Also counts sound below -60 dBFS as silence. Otherwise, only digital silence is, which is what the recorder writes when
        /// it gets no sound. This is for microphones with a noise below about -70 dBFS: with more noise, nothing is silent. A voice
        /// whose loudest parts are below -45 dBFS can lose words.
        /// </param>
        /// <returns>The parts that were removed, in order, with their times in the input.</returns>
        /// <exception cref="XmfWebMException">A file cannot be used, or an argument is not valid.</exception>
        public static IReadOnlyList<XmfWebMPart> Shorten(string inputPath, string outputPath, ulong maxPause, bool quietSound = false)
        {
            byte[] input = ToUtf8(inputPath, nameof(inputPath));
            byte[] output = ToUtf8(outputPath, nameof(outputPath));
            XmfWebMPart[] removed = new XmfWebMPart[Capacity];
            int count = XmfWebMException.Check(Ffi.ShortenFile(input, output, maxPause, quietSound ? QuietSound : 0, removed, Capacity));
            if (count > Capacity)
            {
                // The copy is complete, but its times could not be converted.
                throw new XmfWebMException(XmfWebMError.Internal);
            }

            Array.Resize(ref removed, count);
            return removed;
        }

        /// <summary>Converts a time of the copy to the time in the original file.</summary>
        /// <param name="removed">What <see cref="Shorten"/> returned.</param>
        public static ulong GetOriginalTime(IReadOnlyList<XmfWebMPart> removed, ulong time)
        {
            if (removed == null)
            {
                throw new ArgumentNullException(nameof(removed));
            }

            foreach (XmfWebMPart part in removed)
            {
                if (time < part.Start)
                {
                    break;
                }

                time += part.End - part.Start;
            }

            return time;
        }

        private static byte[] ToUtf8(string path, string name)
        {
            return path == null ? throw new ArgumentNullException(name) : Encoding.UTF8.GetBytes(path + "\0");
        }
    }

    /// <summary>Part of a recording, in nanoseconds.</summary>
    [StructLayout(LayoutKind.Sequential)]
    public struct XmfWebMPart
    {
        public ulong Start;
        public ulong End;
    }
}
