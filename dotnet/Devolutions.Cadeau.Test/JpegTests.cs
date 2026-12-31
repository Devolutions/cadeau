using System;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;

namespace Devolutions.Cadeau.Test
{
    // Checks for the JPEG functions of XmfImage. Run with `Devolutions.Cadeau.Test jpeg`, with xmf next to the executable.
    internal static class JpegTests
    {
        private const uint Width = 40;
        private const uint Height = 30;
        private const uint Step = Width * 4;

        public static void Run()
        {
            string directory = Path.Combine(Path.GetTempPath(), "cadeau-jpeg-" + Guid.NewGuid().ToString("N"));
            Directory.CreateDirectory(directory);
            byte[] pixels = Enumerable.Range(0, (int)(Step * Height)).Select(i => (byte)(i % 4 == 3 ? 255 : i / 40)).ToArray();
            GCHandle pinned = GCHandle.Alloc(pixels, GCHandleType.Pinned);
            try
            {
                IntPtr data = pinned.AddrOfPinnedObject();

                string path = Path.Combine(directory, "image.jpg");
                Assert(XmfImage.SaveJpeg(path, data, Width, Height, Step, 95), "SaveJpeg failed");
                Assert(Load(path).Zip(pixels, (a, b) => Math.Abs(a - b)).Max() < 16, "The image is too different");
                Assert(!XmfImage.SaveJpeg(path, data, Width, Height, Step, 101), "Quality 101 was accepted");
                Assert(XmfImage.SaveJpeg(Path.Combine(directory, "\u6f22.jpg"), data, Width, Height, Step, 75), "Unicode name");
                Assert(File.Exists(Path.Combine(directory, "\u6f22.jpg")), "The Unicode name changed");
                Assert(!XmfImage.SaveJpeg(null, data, Width, Height, Step, 75), "A null name was accepted");
                Console.WriteLine("PASS file");

                byte[] encoded = XmfImage.EncodeJpeg(data, Width, Height, Step, 95);
                Assert(encoded != null && encoded.SequenceEqual(File.ReadAllBytes(path)), "EncodeJpeg is different");
                Assert(XmfImage.EncodeJpeg(IntPtr.Zero, Width, Height, Step, 75) == null, "Null pixels were accepted");
                Console.WriteLine("PASS memory");

                Assert(XmfImage.SaveFile(path, data, Width, Height, Step), "SaveFile failed");
                encoded = XmfImage.EncodeJpeg(data, Width, Height, Step, 90);
                Assert(encoded.SequenceEqual(File.ReadAllBytes(path)), "SaveFile does not use the quality 90");
                Console.WriteLine("PASS SaveFile");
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
