using System;
using System.Collections.Generic;
using System.Linq;
using System.Runtime.InteropServices;
using System.Security.Cryptography;

namespace Devolutions.Cadeau.Test
{
    // Checks for XmfH264Encoder and XmfH264Joiner. Run with `Devolutions.Cadeau.Test h264`, with xmf next to the executable.
    internal static class H264Tests
    {
        private const uint Width = 162;
        private const uint Height = 91;
        private const uint Stride = Width * 4;
        private const ulong Millisecond = 1_000_000;

        private static readonly XmfArea Screen = new XmfArea(0, 0, Width, Height);

        public static void Run()
        {
            foreach (XmfH264Colors colors in new[] { XmfH264Colors.Yuv420, XmfH264Colors.Yuv444, XmfH264Colors.Yuv444V2 })
            {
                // The same program in another language must print the same.
                Console.WriteLine("PASS {0} {1}", colors, TestColors(colors));
            }

            TestPause();
            Console.WriteLine("PASS pause");
            TestPlanes();
            Console.WriteLine("PASS planes");
            TestArguments();
            Console.WriteLine("PASS arguments");
        }

        // Blocks of 3x3 pixels are red, green, blue or white, so 4:2:0 cannot have all their colors.
        private static byte[] Draw(int step)
        {
            byte[] pixels = new byte[Stride * Height];
            for (int i = 0; i < pixels.Length; i += 4)
            {
                int x = i / 4 % (int)Width;
                int y = i / 4 / (int)Width;
                int kind = y >= 32 && y < 48 ? (x / 3 + y / 3 + step) % 4 : 3;
                pixels[i] = (byte)(kind == 2 || kind == 3 ? 220 : 40);
                pixels[i + 1] = (byte)(kind == 1 || kind == 3 ? 220 : 40);
                pixels[i + 2] = (byte)(kind == 0 || kind == 3 ? 220 : 40);
                pixels[i + 3] = 255;
            }

            return pixels;
        }

        private static int CountWrong(byte[] screen, byte[] pixels)
        {
            return screen.Zip(pixels, (a, b) => Math.Abs(a - b)).Count(error => error > 32);
        }

        private static List<XmfH264Packet> Packets(XmfH264Encoder encoder)
        {
            var packets = new List<XmfH264Packet>();
            while (encoder.TryGetPacket(out XmfH264Packet packet))
            {
                packets.Add(packet);
            }

            return packets;
        }

        private static string TestColors(XmfH264Colors colors)
        {
            var config = new XmfH264EncoderConfig { Width = Width, Height = Height, Colors = colors, MinQuantizer = 14 };
            using var encoder = new XmfH264Encoder(config);
            using var decoder = new XmfVideoDecoder(XmfVideoCodec.H264);
            decoder.SetLowDelay(true);
            using var joiner = new XmfH264Joiner(colors);
            joiner.SetThreads(4);
            using var hash = IncrementalHash.CreateHash(HashAlgorithmName.SHA256);
            byte[] screen = new byte[Stride * Height];

            void Receive(List<XmfH264Packet> packets)
            {
                foreach (XmfH264Packet packet in packets)
                {
                    decoder.Decode(packet.Data, 0);
                    Assert(decoder.TryGetFrame(out _), "There is no picture");
                    joiner.TakePicture(packet.Picture, decoder);
                    joiner.ToBgra(packet.Picture, screen, Width, Height, Stride, packet.Areas);
                    hash.AppendData(packet.Data);
                    hash.AppendData(screen);
                }
            }

            byte[] pixels = Draw(0);
            encoder.Encode(pixels, Stride, 0);
            List<XmfH264Packet> first = Packets(encoder);
            Assert(first[0].IsKeyFrame && first[0].Picture == XmfH264Picture.Main, "The first packet is wrong");
            Assert(first.Count == (colors == XmfH264Colors.Yuv420 ? 1 : 2), "The number of pictures is wrong");
            Assert(first[0].Areas.SequenceEqual(new[] { Screen }), "The first areas are wrong");
            Receive(first);
            Assert(encoder.IsComplete, "The image is not complete");

            // The encoder must believe that nothing changed, and then find the change.
            pixels = Draw(1);
            encoder.Encode(pixels, Stride, 33 * Millisecond, new XmfH264FrameOptions { Changed = Array.Empty<XmfArea>() });
            Assert(Packets(encoder).Count == 0, "Nothing changed");
            var moved = new XmfMovedArea { FromX = 3, FromY = 32, To = new XmfArea(0, 32, Width - 3, 16) };
            var options = new XmfH264FrameOptions { Changed = new[] { Screen }, Moved = new[] { moved } };
            GCHandle pinned = GCHandle.Alloc(pixels, GCHandleType.Pinned);
            encoder.Encode(pinned.AddrOfPinnedObject(), Stride, 66 * Millisecond, options);
            pinned.Free();
            List<XmfH264Packet> second = Packets(encoder);
            Assert(second.Count > 0 && !second[0].IsKeyFrame, "The change is missing");
            // The filter of H.264 also changes the edges of the blocks next to the change.
            bool isNear = second[0].Areas.All(area => area.Y >= 16 && area.Y + area.Height <= 64);
            Assert(second[0].Areas.Length > 0 && isNear, "The areas of the change are wrong");
            Receive(second);

            // All the edges are sharp here. Only 4:4:4 shows them well.
            Assert(CountWrong(screen, pixels) < 300 == (colors != XmfH264Colors.Yuv420), "The image of the client is different");

            encoder.SetRate(5_000_000, 20, 0);
            encoder.SetQuality(20, 40);
            encoder.Encode(pixels, Stride, 99 * Millisecond, new XmfH264FrameOptions { KeyFrame = true });
            List<XmfH264Packet> third = Packets(encoder);
            Assert(third[0].IsKeyFrame, "There is no key frame");
            Receive(third);
            return BitConverter.ToString(hash.GetHashAndReset(), 0, 8);
        }

        // Stops the second picture for an image, and gives it its colors later.
        private static void TestPause()
        {
            var config = new XmfH264EncoderConfig { Width = Width, Height = Height, Colors = XmfH264Colors.Yuv444V2, MinQuantizer = 14 };
            using var encoder = new XmfH264Encoder(config);
            encoder.Encode(Draw(0), Stride, 0);
            Packets(encoder);

            encoder.SetSecondPicture(XmfH264SecondPicture.Never);
            byte[] pixels = Draw(1);
            encoder.Encode(pixels, Stride, 33 * Millisecond);
            Assert(Packets(encoder).Single().Picture == XmfH264Picture.Main, "The second picture still comes");
            Assert(encoder.IsComplete, "The main picture is not complete");

            encoder.SetSecondPicture(XmfH264SecondPicture.AtOnce);
            Assert(!encoder.IsComplete, "The colors are missing");
            encoder.Encode(pixels, Stride, 66 * Millisecond, new XmfH264FrameOptions { Changed = Array.Empty<XmfArea>() });
            XmfH264Packet packet = Packets(encoder).Single();
            Assert(packet.Picture == XmfH264Picture.Second && packet.Areas.Length > 0 && encoder.IsComplete, "The colors do not come back");
            Expect<XmfDecodeException>(() => encoder.SetSecondPicture((XmfH264SecondPicture)3));
        }

        // Gives the pictures of one encoder to another one, and to a joiner.
        private static void TestPlanes()
        {
            var config = new XmfH264EncoderConfig { Width = Width, Height = Height, Colors = XmfH264Colors.Yuv444V2, MinQuantizer = 14 };
            using var source = new XmfH264Encoder(config);
            using var copy = new XmfH264Encoder(config);
            using var decoder = new XmfVideoDecoder(XmfVideoCodec.H264);
            decoder.SetLowDelay(true);
            using var joiner = new XmfH264Joiner(XmfH264Colors.Yuv444V2, XmfH264MainChroma.Average);
            byte[] screen = new byte[Stride * Height];
            byte[] pixels = Draw(0);

            copy.GetPictureSize(out uint width, out uint height);
            source.Encode(pixels, Stride, 0);
            foreach (XmfH264Packet packet in Packets(source))
            {
                decoder.Decode(packet.Data, 0);
                Assert(decoder.TryGetFrame(out _), "There is no picture");
                XmfYuvPlanes planes = decoder.GetCodedPlanes();
                Assert(planes.Format == XmfYuvFormat.I420 && planes.Width == width && planes.Height == height, "The size is wrong");
                copy.Encode(packet.Picture, planes, 0);
                Assert(Packets(copy).Single().Picture == packet.Picture, "The packet is of another picture");
                joiner.SetPicture(packet.Picture, planes);
                joiner.ToBgra(packet.Picture, screen, Width, Height, Stride, packet.Areas);
            }

            Assert(CountWrong(screen, pixels) < 300, "The joined image is different");

            // The picture of the decoder is the second one now. Only the area changes.
            byte[] part = new byte[Stride * Height];
            decoder.ToBgra(part, Width, Height, Stride, new[] { new XmfArea(3, 5, 2, 1) });
            int first = (int)(5 * Stride + 3 * 4);
            bool isRight = part.Select((value, i) => i >= first && i < first + 8 ? i % 4 != 3 || value == 255 : value == 0).All(x => x);
            Assert(isRight && part[first + 3] == 255, "The wrong pixels were drawn");
        }

        private static void TestArguments()
        {
            Expect<XmfDecodeException>(() => new XmfH264Encoder(new XmfH264EncoderConfig { Width = Width }));
            Expect<XmfDecodeException>(() => new XmfH264Joiner((XmfH264Colors)3));

            using var encoder = new XmfH264Encoder(new XmfH264EncoderConfig { Width = Width, Height = Height });
            Expect<ArgumentException>(() => encoder.Encode(new byte[Stride], Stride, 0));
            Expect<ArgumentNullException>(() => encoder.Encode(null, Stride, 0));
            Expect<XmfDecodeException>(() => encoder.SetRate(1, 0, 0));
            Expect<XmfDecodeException>(() => encoder.Encode(XmfH264Picture.Second, default, 0));

            using var joiner = new XmfH264Joiner(XmfH264Colors.Yuv420);
            using var decoder = new XmfVideoDecoder(XmfVideoCodec.H264);
            byte[] screen = new byte[Stride * Height];
            Expect<XmfDecodeException>(() => joiner.TakePicture(XmfH264Picture.Main, decoder));
            Expect<XmfDecodeException>(() => joiner.ToBgra(XmfH264Picture.Main, screen, Width, Height, Stride, new[] { Screen }));
            Expect<XmfDecodeException>(() => decoder.GetCodedPlanes());
            Expect<ArgumentNullException>(() => joiner.ToBgra(XmfH264Picture.Main, screen, Width, Height, Stride, null));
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
