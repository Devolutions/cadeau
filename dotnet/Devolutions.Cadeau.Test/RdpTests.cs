using System;
using System.Linq;
using System.Runtime.InteropServices;

namespace Devolutions.Cadeau.Test
{
    // Checks for XmfRdpServer, XmfRdpClient and XmfRdpVideoDecoder. Run with `Devolutions.Cadeau.Test rdp`, with xmf next to the
    // executable.
    internal static class RdpTests
    {
        private const uint Width = 160;
        private const uint Height = 90;
        private const uint Stride = Width * 4;

        public static void Run()
        {
            byte[] pixels = Enumerable.Repeat((byte)230, (int)(Stride * Height)).ToArray();
            GCHandle pinned = GCHandle.Alloc(pixels, GCHandleType.Pinned);
            try
            {
                foreach (XmfRdpCodec codec in new[] { XmfRdpCodec.Avc420, XmfRdpCodec.Avc444, XmfRdpCodec.Avc444V2 })
                {
                    Array.Fill(pixels, (byte)230);
                    TestCodec(codec, pixels, pinned.AddrOfPinnedObject());
                    Console.WriteLine("PASS {0}", codec);
                }
            }
            finally
            {
                pinned.Free();
            }

            TestVideo(pixels);
            Console.WriteLine("PASS video");
            Expect<XmfDecodeException>(() => new XmfRdpServer(new XmfRdpServerConfig { Codec = XmfRdpCodec.Avc420 }));
            Console.WriteLine("PASS arguments");
        }

        private static void TestCodec(XmfRdpCodec codec, byte[] pixels, IntPtr data)
        {
            var config = new XmfRdpServerConfig { Codec = codec, Width = Width, Height = Height, Quantizer = 10, LateAuxiliaryView = true };
            using var server = new XmfRdpServer(config);
            using var client = new XmfRdpClient();
            byte[] surface = new byte[pixels.Length];

            XmfRdpMessage first = server.Encode(pixels, Stride, null, 0);
            Assert(first.IsKeyFrame && first.Bounds.Width == Width && first.Bounds.Height == Height, "The first message is wrong");
            client.Decode(codec, first.Data, surface, Width, Height, Stride);
            Assert(client.GetRects().Single().Equals(new XmfRdpRect(0, 0, Width, Height)), "The first area is wrong");
            Assert(server.Encode(pixels, Stride, new[] { first.Bounds }, 1_000_000) == null, "Nothing changed");

            for (int i = 0; i < 40; i++)
            {
                pixels[((20 + i / 8) * Width + 50 + i % 8) * 4] = 10;
            }

            XmfRdpMessage second = server.Encode(data, Stride, new[] { new XmfRdpRect(50, 20, 8, 5) }, 2_000_000);
            Assert(!second.IsKeyFrame && second.Bounds.Equals(new XmfRdpRect(48, 16, 16, 16)), "The second message is wrong");
            GCHandle message = GCHandle.Alloc(second.Data, GCHandleType.Pinned);
            GCHandle pinned = GCHandle.Alloc(surface, GCHandleType.Pinned);
            client.Decode(codec, message.AddrOfPinnedObject(), (ulong)second.Data.Length, pinned.AddrOfPinnedObject(), Width, Height, Stride);
            pinned.Free();
            message.Free();

            while (server.CanRefine && server.Refine(3_000_000) is XmfRdpMessage last)
            {
                client.Decode(codec, last.Data, surface, Width, Height, Stride);
            }

            bool isClose = surface.Zip(pixels, (a, b) => Math.Abs(a - b)).Where((_, i) => i % 4 != 3).Max() < 24;
            Assert(codec == XmfRdpCodec.Avc420 || isClose, "The surface of the client is different");

            Expect<ArgumentException>(() => client.Decode(codec, second.Data, new byte[Stride], Width, Height, Stride));
            Expect<ArgumentException>(() => server.Encode(new byte[Stride], Stride, null, 4_000_000));
            client.Reset();
            Assert(client.GetRects().Length == 0, "There are areas after a reset");
            Expect<XmfDecodeException>(() => client.Decode(codec, second.Data, surface, Width, Height, Stride));
            server.RequestKeyFrame();
            Assert(server.Encode(pixels, Stride, null, 5_000_000).IsKeyFrame, "There is no key frame");
        }

        private static void TestVideo(byte[] pixels)
        {
            Array.Fill(pixels, (byte)255);
            using var server = new XmfRdpServer(new XmfRdpServerConfig { Codec = XmfRdpCodec.Avc420, Width = Width, Height = Height });
            byte[] message = server.Encode(pixels, Stride, null, 0).Data;
            // The areas come first: their number, then 8 bytes and 2 bytes for each one.
            byte[] sample = message.Skip(4 + 10 * BitConverter.ToInt32(message, 0)).ToArray();

            byte[] sets = XmfRdpVideoDecoder.GetParameterSets(sample);
            Assert(sets.Length > 8 && sets.SequenceEqual(sample.Take(sets.Length)), "The parameter sets are wrong");
            using var decoder = new XmfRdpVideoDecoder();
            Assert(!decoder.Decode(sets) && decoder.Width == 0, "The parameter sets have a picture");
            Expect<XmfDecodeException>(() => decoder.ToBgra());
            Assert(decoder.Decode(sample), "There is no picture");
            // The pictures of a surface have whole blocks of 16x16.
            Assert(decoder.Width == Width && decoder.Height == (Height + 15) / 16 * 16, "The size is wrong");
            Assert(decoder.ToBgra().All(value => value > 250), "The picture is not white");
        }

        private static void Expect<T>(Action action) where T : Exception
        {
            try
            {
                action();
            }
            catch (T)
            {
                return;
            }

            throw new Exception(typeof(T).Name + " was expected");
        }

        private static void Assert(bool condition, string message)
        {
            if (!condition)
            {
                throw new Exception(message);
            }
        }
    }
}
