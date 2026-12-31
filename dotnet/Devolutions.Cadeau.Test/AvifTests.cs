using System;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;

namespace Devolutions.Cadeau.Test
{
    // Checks that XmfImage loads AVIF files. Run with `Devolutions.Cadeau.Test avif <file>`, with xmf next to the executable.
    // The file is rust/xmf-avif/tests/data/i444-alpha.avif.
    internal static class AvifTests
    {
        public static void Run(string source)
        {
            IntPtr data = IntPtr.Zero;
            uint width = 0, height = 0, step = 0;
            Assert(XmfImage.LoadFile(source, ref data, ref width, ref height, ref step), "LoadFile failed");
            Assert(width == 83 && height == 61 && step == 83 * 4, "The size is wrong");
            byte[] pixels = new byte[step * height];
            Marshal.Copy(data, pixels, 0, pixels.Length);
            XmfImage.FreeData(data);
            Assert(pixels.Where((_, i) => i % 4 == 3).Any(alpha => alpha < 255), "The image is opaque");
            Console.WriteLine("PASS LoadFile");

            string path = Path.Combine(Path.GetTempPath(), "cadeau-" + Guid.NewGuid().ToString("N") + ".avif");
            GCHandle pinned = GCHandle.Alloc(pixels, GCHandleType.Pinned);
            try
            {
                bool isSaved = XmfImage.SaveFile(path, pinned.AddrOfPinnedObject(), width, height, step);
                Assert(!isSaved && !File.Exists(path), "SaveFile made a file");
                File.WriteAllBytes(path, File.ReadAllBytes(source).Take(1000).ToArray());
                Assert(!XmfImage.LoadFile(path, ref data, ref width, ref height, ref step), "A damaged file was loaded");
                Console.WriteLine("PASS errors");
            }
            finally
            {
                pinned.Free();
                File.Delete(path);
            }
        }

        private static void Assert(bool condition, string message)
        {
            if (!condition)
            {
                throw new InvalidOperationException(message);
            }
        }
    }
}
