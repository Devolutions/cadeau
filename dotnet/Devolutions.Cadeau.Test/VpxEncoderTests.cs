using System;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;

namespace Devolutions.Cadeau.Test
{
    // Checks for XmfVpxEncoder and XmfYCbCr. Run with `Devolutions.Cadeau.Test vpx`, with xmf next to the executable.
    internal static class VpxEncoderTests
    {
        private const uint Width = 33;
        private const uint Height = 19;

        // A 33x19 VP9 key frame in 4:4:4, filled with one color: Y 53, U 99, V 255.
        private static readonly byte[] RedFrame = Convert.FromBase64String(
            "o0mDQgAAQAAkABwSDgwAAAAQAABzIf///g+cA3////4nSG3////3T0wVInv74A==");

        public static void Run()
        {
            foreach (Action test in new Action[]
            {
                EncodesImagesIn444,
                EncodesBgra,
                EncodesTransparency,
                RefusesWrongFormats,
                RefusesOldImages,
                ConvertsBothWays,
                ConversionsCheckTheirArguments,
            })
            {
                test();
                Console.WriteLine($"PASS {test.Method.Name}");
            }
        }

        private static void EncodesImagesIn444()
        {
            using XmfVpxDecoder source = NewDecoder();
            using XmfVpxImage image = Decode(source, RedFrame);
            Assert(image.Format == XmfVpxImageFormat.I444, "Wrong source format");
            XmfVpxEncoderOptions options = new XmfVpxEncoderOptions { MaxQuantizer = 30, ImageFormat = XmfVpxImageFormat.I444 };
            using XmfVpxEncoder encoder = new XmfVpxEncoder(NewConfig(XmfVpxCodec.VP9), options);
            using XmfVpxDecoder decoder = NewDecoder();
            for (int time = 0; time < 3; time++)
            {
                XmfVpxEncodeFlags flags = time == 2 ? XmfVpxEncodeFlags.ForceKeyFrame : XmfVpxEncodeFlags.None;
                XmfVpxEncodedFrame frame = encoder.Encode(image, time * 100, 100, flags);
                Assert(frame != null && frame.Data.Length > 0 && frame.Alpha == null, "No encoded frame");
                using XmfVpxImage decoded = Decode(decoder, frame.Data);
                AssertRed(decoded);
            }
        }

        private static void EncodesBgra()
        {
            XmfVpxEncoderOptions options = new XmfVpxEncoderOptions { ImageFormat = XmfVpxImageFormat.I444 };
            using XmfVpxEncoder encoder = new XmfVpxEncoder(NewConfig(XmfVpxCodec.VP9), options);
            byte[] pixels = Enumerable.Repeat(new byte[] { 0, 0, 255, 0 }, (int)(Width * Height)).SelectMany(pixel => pixel).ToArray();
            GCHandle pinned = GCHandle.Alloc(pixels, GCHandleType.Pinned);
            try
            {
                XmfVpxEncodedFrame frame = encoder.Encode(pinned.AddrOfPinnedObject(), Width * 4, 0, 100);
                Assert(frame != null && frame.Data.Length > 0 && frame.Alpha == null, "No encoded frame");
                using XmfVpxDecoder decoder = NewDecoder();
                using XmfVpxImage decoded = Decode(decoder, frame.Data);
                AssertRed(decoded);
                AssertFails(XmfVpxEncoderErrorCode.VpxError, () => encoder.Encode(pinned.AddrOfPinnedObject(), Width * 4 - 1, 100, 100));
                AssertFails(XmfVpxEncoderErrorCode.VpxError, () => encoder.Encode(IntPtr.Zero, Width * 4, 100, 100));
            }
            finally
            {
                pinned.Free();
            }
        }

        // From the pixels of a program to a file, and back.
        private static void EncodesTransparency()
        {
            byte[] pixels = new byte[Width * Height * 4];
            for (int i = 0; i < pixels.Length; i += 4)
            {
                // A blue square, half transparent, on a transparent background.
                bool isInside = i / 4 % Width >= 8 && i / 4 / Width >= 8;
                (pixels[i], pixels[i + 3]) = (255, isInside ? (byte)128 : (byte)0);
            }

            string path = Path.Combine(Path.GetTempPath(), Path.GetRandomFileName() + ".webm");
            GCHandle pinned = GCHandle.Alloc(pixels, GCHandleType.Pinned);
            try
            {
                foreach ((XmfVpxCodec codec, XmfWebMCodec webmCodec) in new[] { (XmfVpxCodec.VP8, XmfWebMCodec.VP8), (XmfVpxCodec.VP9, XmfWebMCodec.VP9) })
                {
                    XmfVpxEncoderOptions options = new XmfVpxEncoderOptions { Transparency = XmfVpxTransparency.Transparent, AlphaQuantizer = 4 };
                    using (XmfVpxEncoder encoder = new XmfVpxEncoder(NewConfig(codec), options))
                    using (XmfWebMWriter writer = new XmfWebMWriter(path))
                    {
                        XmfWebMTrack track = new XmfWebMTrack
                        {
                            Type = XmfWebMTrackType.Video,
                            Codec = webmCodec,
                            Width = Width,
                            Height = Height,
                            Colors = XmfWebMColors.Recorder,
                            IsTransparent = true,
                        };
                        uint number = writer.AddTrack(track);
                        for (int time = 0; time < 3; time++)
                        {
                            XmfVpxEncodedFrame frame = encoder.Encode(pinned.AddrOfPinnedObject(), Width * 4, time * 100, 100);
                            Assert(frame.Alpha.Length > 0 && frame.IsKeyFrame == (time == 0), "Wrong frame");
                            writer.WriteFrame(number, frame, (ulong)time * 100_000_000);
                        }

                        writer.Finish();
                    }

                    using XmfWebMReader reader = new XmfWebMReader(path);
                    Assert(reader.Tracks[0].IsTransparent, "Opaque track");
                    using XmfVideoDecoder decoder = new XmfVideoDecoder(reader.Tracks[0]);
                    int count = 0;
                    while (reader.TryReadFrame(out XmfWebMFrame frame))
                    {
                        decoder.Decode(frame);
                        Assert(decoder.TryGetFrame(out _), "No picture");
                        byte[] decoded = decoder.ToBgra();
                        Assert(decoded.Zip(pixels, (a, b) => Math.Abs(a - b)).Max() <= 8, "Wrong pixels");
                        count++;
                    }

                    Assert(count == 3, "Wrong number of pictures");
                }

                XmfVpxEncoderOptions wrong = new XmfVpxEncoderOptions { AlphaQuantizer = 64 };
                AssertFails(XmfVpxEncoderErrorCode.InvalidParam, () => new XmfVpxEncoder(NewConfig(XmfVpxCodec.VP9), wrong));
            }
            finally
            {
                pinned.Free();
                File.Delete(path);
            }
        }

        private static void AssertRed(XmfVpxImage image)
        {
            Assert(image.Width == Width && image.Height == Height, "Wrong size");
            Assert(image.Format == XmfVpxImageFormat.I444, "Wrong format");
            foreach ((XmfVpxPlane plane, byte value) in new[]
            {
                (XmfVpxPlane.Y, (byte)53),
                (XmfVpxPlane.U, (byte)99),
                (XmfVpxPlane.V, (byte)255),
            })
            {
                byte[] row = new byte[Width];
                Marshal.Copy(image.GetPlane(plane) + (int)(Height - 1) * image.GetStride(plane), row, 0, row.Length);
                Assert(row.All(sample => Math.Abs(sample - value) <= 3), $"Wrong samples in {plane}");
            }
        }

        private static void RefusesWrongFormats()
        {
            XmfVpxEncoderOptions Options(XmfVpxImageFormat format) => new XmfVpxEncoderOptions { ImageFormat = format };

            AssertFails(XmfVpxEncoderErrorCode.InvalidParam, () => new XmfVpxEncoder(NewConfig(XmfVpxCodec.VP8), Options(XmfVpxImageFormat.I444)));
            AssertFails(XmfVpxEncoderErrorCode.InvalidParam, () => new XmfVpxEncoder(NewConfig(XmfVpxCodec.VP9), Options(XmfVpxImageFormat.I422)));
            AssertFails(XmfVpxEncoderErrorCode.InvalidParam, () => new XmfVpxEncoder(NewConfig(XmfVpxCodec.VP9), new XmfVpxEncoderOptions { MaxQuantizer = 64 }));

            using XmfVpxDecoder source = NewDecoder();
            using XmfVpxImage image = Decode(source, RedFrame);
            foreach (XmfVpxEncoderOptions options in new[] { null, new XmfVpxEncoderOptions(), Options(XmfVpxImageFormat.I420) })
            {
                using XmfVpxEncoder encoder = new XmfVpxEncoder(NewConfig(XmfVpxCodec.VP9), options);
                AssertFails(XmfVpxEncoderErrorCode.VpxError, () => encoder.Encode(image, 0, 100));
            }
        }

        private static void RefusesOldImages()
        {
            using XmfVpxDecoder source = NewDecoder();
            using XmfVpxImage old = Decode(source, RedFrame);
            using XmfVpxImage current = Decode(source, RedFrame);
            XmfVpxEncoderOptions options = new XmfVpxEncoderOptions { ImageFormat = XmfVpxImageFormat.I444 };
            XmfVpxEncoder encoder = new XmfVpxEncoder(NewConfig(XmfVpxCodec.VP9), options);
            AssertThrows<InvalidOperationException>(() => encoder.Encode(old, 0, 100));
            Assert(encoder.Encode(current, 0, 100) != null, "No encoded frame");
            encoder.Dispose();
            AssertThrows<ObjectDisposedException>(() => encoder.Encode(current, 100, 100));
        }

        private static void ConvertsBothWays()
        {
            foreach (XmfChromaFormat format in new[] { XmfChromaFormat.I420, XmfChromaFormat.I444 })
            {
                // Columns of red and blue. With 4:2:0, the pixels of a pair must have the same color, and the size must be even.
                int step = format == XmfChromaFormat.I420 ? 2 : 1;
                int width = (int)Width / step * step;
                int height = (int)Height / step * step;
                byte[] pixels = new byte[width * height * 4];
                for (int i = 0; i < pixels.Length; i += 4)
                {
                    bool isRed = i / 4 % width / step % 2 == 0;
                    (pixels[i], pixels[i + 2], pixels[i + 3]) = isRed ? ((byte)0, (byte)255, (byte)255) : ((byte)255, (byte)0, (byte)255);
                }

                int chromaStride = (width + step - 1) / step;
                int[] strides = { width, chromaStride, chromaStride };
                int chromaSize = chromaStride * ((height + step - 1) / step);
                IntPtr planes = Marshal.AllocHGlobal(width * height + 2 * chromaSize);
                GCHandle pinned = GCHandle.Alloc(pixels, GCHandleType.Pinned);
                byte[] result = new byte[pixels.Length];
                GCHandle pinnedResult = GCHandle.Alloc(result, GCHandleType.Pinned);
                try
                {
                    IntPtr u = planes + width * height;
                    IntPtr[] starts = { planes, u, u + chromaSize };
                    XmfYCbCr.FromBgra(format, pinned.AddrOfPinnedObject(), width * 4, starts, strides, (uint)width, (uint)height);
                    XmfYCbCr.ToBgra(format, starts, strides, pinnedResult.AddrOfPinnedObject(), width * 4, (uint)width, (uint)height);
                }
                finally
                {
                    pinnedResult.Free();
                    pinned.Free();
                    Marshal.FreeHGlobal(planes);
                }

                Assert(result.Zip(pixels, (a, b) => Math.Abs(a - b)).Max() <= 4, $"Wrong colors in {format}");
            }
        }

        private static void ConversionsCheckTheirArguments()
        {
            int[] strides = { 4, 4, 4 };
            IntPtr memory = Marshal.AllocHGlobal(64);
            try
            {
                IntPtr[] planes = { memory, memory + 16, memory + 32 };
                AssertThrows<ArgumentException>(() => XmfYCbCr.FromBgra(XmfChromaFormat.I422, memory + 48, 16, planes, strides, 4, 1));
                AssertThrows<ArgumentException>(() => XmfYCbCr.FromBgra(XmfChromaFormat.I444, IntPtr.Zero, 16, planes, strides, 4, 1));
                AssertThrows<ArgumentException>(() => XmfYCbCr.FromBgra(XmfChromaFormat.I444, memory + 48, 15, planes, strides, 4, 1));
                AssertThrows<ArgumentException>(() => XmfYCbCr.ToBgra(XmfChromaFormat.I444, planes, new[] { 4, 4, 3 }, memory + 48, 16, 4, 1));
                AssertThrows<ArgumentException>(() => XmfYCbCr.ToBgra(XmfChromaFormat.I444, planes, new[] { 4, 4 }, memory + 48, 16, 4, 1));
                AssertThrows<ArgumentException>(() => XmfYCbCr.ToBgra(XmfChromaFormat.I444, null, strides, memory + 48, 16, 4, 1));
            }
            finally
            {
                Marshal.FreeHGlobal(memory);
            }
        }

        private static XmfVpxEncoderConfig NewConfig(XmfVpxCodec codec)
        {
            return new XmfVpxEncoderConfig
            {
                Codec = codec,
                Width = Width,
                Height = Height,
                Bitrate = 1000,
                TimebaseNumerator = 1,
                TimebaseDenominator = 1000,
                Threads = 1,
            };
        }

        private static XmfVpxDecoder NewDecoder()
        {
            return new XmfVpxDecoder(new XmfVpxDecoderConfig { Threads = 1, Codec = XmfVpxCodec.VP9 });
        }

        private static XmfVpxImage Decode(XmfVpxDecoder decoder, byte[] frame)
        {
            Assert(decoder.Decode(frame), "Decode failed");
            return decoder.GetNextFrame() ?? throw new InvalidOperationException("No decoded image");
        }

        private static void AssertFails(XmfVpxEncoderErrorCode code, Action action)
        {
            try
            {
                action();
            }
            catch (XmfVpxEncoderException error) when (error.Error.Code == code)
            {
                return;
            }

            throw new InvalidOperationException($"Expected {code}");
        }

        private static void AssertThrows<T>(Action action) where T : Exception
        {
            try
            {
                action();
            }
            catch (T)
            {
                return;
            }

            throw new InvalidOperationException($"Expected {typeof(T).Name}");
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
