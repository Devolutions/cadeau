using System;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;

namespace Devolutions.Cadeau.Test
{
    // Checks for the WebP functions of XmfImage. Run with `Devolutions.Cadeau.Test webp`, with xmf next to the executable.
    internal static class WebPTests
    {
        private const uint Width = 40;
        private const uint Height = 30;
        private const uint Step = Width * 4;

        public static void Run()
        {
            string directory = Path.Combine(Path.GetTempPath(), "cadeau-webp-" + Guid.NewGuid().ToString("N"));
            Directory.CreateDirectory(directory);
            byte[] pixels = Enumerable.Range(0, (int)(Step * Height)).Select(i => (byte)(i % 4 == 3 ? 255 : i / 40)).ToArray();
            GCHandle pinned = GCHandle.Alloc(pixels, GCHandleType.Pinned);
            try
            {
                IntPtr data = pinned.AddrOfPinnedObject();

                string lossless = Path.Combine(directory, "lossless.webp");
                Assert(XmfImage.SaveLosslessWebP(lossless, data, Width, Height, Step, 0), "SaveLosslessWebP failed");
                Assert(Load(lossless).SequenceEqual(pixels), "The lossless image changed");
                Assert(!XmfImage.SaveLosslessWebP(lossless, data, Width, Height, Step, 10), "Level 10 was accepted");
                Console.WriteLine("PASS lossless");

                string lossy = Path.Combine(directory, "lossy.webp");
                Assert(XmfImage.SaveWebP(lossy, data, Width, Height, Step, 75), "SaveWebP failed");
                Assert(Load(lossy).Zip(pixels, (a, b) => Math.Abs(a - b)).Max() < 24, "The lossy image is too different");
                Assert(!XmfImage.SaveWebP(lossy, data, Width, Height, Step, 101), "Quality 101 was accepted");
                Assert(XmfImage.SaveWebP(Path.Combine(directory, "\u6f22.webp"), data, Width, Height, Step, 75), "Unicode name");
                Assert(File.Exists(Path.Combine(directory, "\u6f22.webp")), "The Unicode name changed");
                Assert(!XmfImage.SaveWebP(null, data, Width, Height, Step, 75), "A null name was accepted");
                Console.WriteLine("PASS lossy");

                byte[] encoded = XmfImage.EncodeWebP(data, Width, Height, Step, 75);
                Assert(encoded != null && encoded.SequenceEqual(File.ReadAllBytes(lossy)), "EncodeWebP is different");
                Assert(XmfImage.EncodeWebP(IntPtr.Zero, Width, Height, Step, 75) == null, "Null pixels were accepted");
                Console.WriteLine("PASS memory");
            }
            finally
            {
                pinned.Free();
                Directory.Delete(directory, true);
            }
        }

        private static byte[] Load(string path)
        {
            IntPtr data = IntPtr.Zero;
            uint width = 0, height = 0, step = 0;
            Assert(XmfImage.LoadFile(path, ref data, ref width, ref height, ref step), "LoadFile failed");
            Assert(width == Width && height == Height && step == Step, "The size changed");
            byte[] pixels = new byte[step * height];
            Marshal.Copy(data, pixels, 0, pixels.Length);
            XmfImage.FreeData(data);
            return pixels;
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
