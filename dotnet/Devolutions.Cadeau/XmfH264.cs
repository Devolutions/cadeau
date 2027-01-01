using Microsoft.Win32.SafeHandles;
using System;
using System.Runtime.InteropServices;

namespace Devolutions.Cadeau
{
    /// <summary>Colors of H.264 pictures. The encoder and the joiner must have the same.</summary>
    public enum XmfH264Colors : uint
    {
        /// <summary>One picture, in which 2x2 pixels share a color. This blurs colored text.</summary>
        Yuv420 = 0,

        /// <summary>
        /// All the colors, for decoders that only support 4:2:0: a main picture as with <see cref="Yuv420"/>, and a second one with the colors
        /// that it leaves out. Both use the same encoder and the same decoder. The second one has the colors of the odd rows in blocks of 8 rows.
        /// </summary>
        Yuv444 = 1,

        /// <summary>
        /// Same as <see cref="Yuv444"/>, but the second picture has the colors of the odd columns side by side. It needs fewer bits.
        /// </summary>
        Yuv444V2 = 2,
    }

    /// <summary>Kinds of pictures.</summary>
    public enum XmfH264Picture : uint
    {
        Main = 0,

        /// <summary>Only with 4:4:4.</summary>
        Second = 1,
    }

    /// <summary>When the encoder makes the second picture of 4:4:4.</summary>
    public enum XmfH264SecondPicture : uint
    {
        /// <summary>With each main picture that needs it. With a bitrate, the main picture comes first.</summary>
        AtOnce = 0,

        /// <summary>
        /// After large changes, only for what stays the same for a tenth of a second: see <see cref="XmfH264EncoderConfig.LateColors"/>.
        /// </summary>
        Late = 1,

        /// <summary>
        /// Not at all: new parts of the image are as with <see cref="XmfH264Colors.Yuv420"/>, and need as few bits. What does not change keeps
        /// its colors, except next to a change.
        /// </summary>
        Never = 2,
    }

    /// <summary>What the main picture of 4:4:4 has as U and V of 2x2 pixels.</summary>
    public enum XmfH264MainChroma : uint
    {
        /// <summary>The joiner finds it from the pictures.</summary>
        Detect = 0,

        /// <summary>Their average. <see cref="XmfH264Encoder"/> does this.</summary>
        Average = 1,

        /// <summary>The color of the first pixel. Some other encoders do this.</summary>
        First = 2,
    }

    /// <summary>Settings of an <see cref="XmfH264Encoder"/>. For the numbers except the size, 0 is the usual value.</summary>
    [StructLayout(LayoutKind.Sequential)]
    public struct XmfH264EncoderConfig
    {
        internal uint StructSize;

        /// <summary>Width of the images in pixels.</summary>
        public uint Width;

        /// <summary>Height of the images in pixels.</summary>
        public uint Height;

        public XmfH264Colors Colors;

        private uint cropping;

        /// <summary>Bits per second that the connection can carry, from 10000. 0: no limit. Everything then has the quality of
        /// <see cref="MinQuantizer"/>.</summary>
        public uint Bitrate;

        /// <summary>Largest number of images per second, up to 60. It matters for the bitrate. 0 is the same as 30.</summary>
        public uint FrameRate;

        /// <summary>Quantizer of the best quality, from 12 (best) to 51. 0 is the same as 22.</summary>
        public uint MinQuantizer;

        /// <summary>
        /// Quantizer of the lowest quality, from <see cref="MinQuantizer"/> to 51. 0 is the same as 44, or <see cref="MinQuantizer"/> if it is
        /// larger.
        /// </summary>
        public uint MaxQuantizer;

        /// <summary>
        /// Largest size of a packet in bytes, from 1000. What does not fit is in the next ones. 0: it depends on the bitrate.
        /// </summary>
        public uint MaxFrameSize;

        /// <summary>Largest size of a slice in bytes, from 1000. 0: no limit.</summary>
        public uint MaxSliceSize;

        private uint cabac;

        /// <summary>
        /// Largest number of threads that work on an image, the one of the caller included. 0 is the same as 1.
        /// </summary>
        public uint Threads;

        private uint lateColors;

        /// <summary>Largest number of areas of a packet. They are then larger, or wait for the next packet. 0: no limit.</summary>
        public uint MaxAreas;

        /// <summary>
        /// Whether the stream says which columns and rows at the edges to hide. Otherwise the pictures have whole blocks of 16 pixels, and repeat
        /// the last column and row. Only for <see cref="XmfH264Colors.Yuv420"/>, and images of at least 16x16 pixels.
        /// </summary>
        public bool Cropping
        {
            get => this.cropping != 0;
            set => this.cropping = value ? 1u : 0u;
        }

        /// <summary>Whether the packets use CABAC. They are smaller, but not every decoder supports it.</summary>
        public bool Cabac
        {
            get => this.cabac != 0;
            set => this.cabac = value ? 1u : 0u;
        }

        /// <summary>
        /// For 4:4:4, whether large changes have their colors only when they stay the same for a tenth of a second. Colored text that moves is
        /// blurred until then, as with 4:2:0, but it needs fewer bits and less time.
        /// </summary>
        public bool LateColors
        {
            get => this.lateColors != 0;
            set => this.lateColors = value ? 1u : 0u;
        }
    }

    /// <summary>A part of the image that was at another place in the previous one.</summary>
    [StructLayout(LayoutKind.Sequential)]
    public struct XmfMovedArea
    {
        /// <summary>The column where it was.</summary>
        public uint FromX;

        /// <summary>The row where it was.</summary>
        public uint FromY;

        /// <summary>Where it is now.</summary>
        public XmfArea To;
    }

    /// <summary>What the application knows about an image, and what it wants.</summary>
    public sealed class XmfH264FrameOptions
    {
        /// <summary>Makes a key frame, for a decoder that is new or that lost a packet.</summary>
        public bool KeyFrame { get; set; }

        /// <summary>
        /// Replaces the whole picture in parts, one in each of the next packets, so that none of them is large. A decoder can start there, and has
        /// the right picture after them. Many decoders give no picture before that: the client must then draw the whole image. With 4:4:4, this is
        /// the same as <see cref="KeyFrame"/>.
        /// </summary>
        public bool Refresh { get; set; }

        /// <summary>
        /// The areas that can be different from the previous image, or null if this is not known. If it is empty, nothing changed. The encoder
        /// compares them, so they can be too large. It does not look at the others. They can overlap, and what is outside of the image is ignored.
        /// </summary>
        public XmfArea[] Changed { get; set; }

        /// <summary>
        /// Areas that moved since the previous image, or null. The encoder checks them, so they can be wrong. They also count as changed.
        /// </summary>
        public XmfMovedArea[] Moved { get; set; }
    }

    /// <summary>A packet for the decoder, and what it changes.</summary>
    public sealed class XmfH264Packet
    {
        /// <summary>The H.264 data, with start codes. It always has one picture.</summary>
        public byte[] Data { get; internal set; }

        public XmfH264Picture Picture { get; internal set; }

        /// <summary>Whether a new decoder can start with it.</summary>
        public bool IsKeyFrame { get; internal set; }

        /// <summary>Average quantizer of what changed.</summary>
        public uint Quantizer { get; internal set; }

        /// <summary>
        /// The areas to draw, in pixels of the image, for both kinds of pictures. They do not overlap. There can be none.
        /// </summary>
        public XmfArea[] Areas { get; internal set; }
    }

    /// <summary>
    /// Encodes the images of a screen. It can be used from any thread, but only by one at a time.
    /// </summary>
    /// <remarks>
    /// Only what changed is encoded. The decoder must get all the packets, in their order. When the connection is too slow, encode fewer images: a
    /// packet has all the changes since the one before. What does not fit in the bitrate comes later: while <see cref="IsComplete"/> is false,
    /// encode the same image again from time to time, with no changed area. An image of another size needs a new encoder.
    /// </remarks>
    public sealed class XmfH264Encoder : IDisposable
    {
        private const uint KeyFrameFlag = 1;

        private const uint RefreshFlag = 2;

        /// <summary>What <c>fixed</c> gives for an empty array is null, which means that the areas are not known.</summary>
        private static readonly XmfArea[] NoArea = new XmfArea[1];

        private readonly EncoderHandle handle;

        private readonly uint width;

        private readonly uint height;

        private sealed class EncoderHandle : SafeHandleZeroOrMinusOneIsInvalid
        {
            private EncoderHandle() : base(ownsHandle: true) { }

            protected override bool ReleaseHandle()
            {
                Ffi.Free(this.handle);
                return true;
            }
        }

        [StructLayout(LayoutKind.Sequential)]
        private unsafe struct RawOptions
        {
            public uint StructSize;
            public uint Flags;
            public XmfArea* Changed;
            public UIntPtr ChangedCount;
            public XmfMovedArea* Moved;
            public UIntPtr MovedCount;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct RawPacket
        {
            public uint StructSize;
            public XmfH264Picture Picture;
            public uint IsKeyFrame;
            public uint Quantizer;
            public IntPtr Data;
            public UIntPtr Size;
            public IntPtr Areas;
            public UIntPtr AreaCount;
        }

        private static class Ffi
        {
            private const string Lib = "xmf";

            [DllImport(Lib, EntryPoint = "XmfH264Encoder_New")]
            public static extern EncoderHandle New(in XmfH264EncoderConfig config);

            [DllImport(Lib, EntryPoint = "XmfH264Encoder_Free")]
            public static extern void Free(IntPtr encoder);

            [DllImport(Lib, EntryPoint = "XmfH264Encoder_SetRate")]
            public static extern int SetRate(EncoderHandle encoder, uint bitrate, uint frameRate, uint maxFrameSize);

            [DllImport(Lib, EntryPoint = "XmfH264Encoder_SetQuality")]
            public static extern int SetQuality(EncoderHandle encoder, uint minQuantizer, uint maxQuantizer);

            [DllImport(Lib, EntryPoint = "XmfH264Encoder_SetSecondPicture")]
            public static extern int SetSecondPicture(EncoderHandle encoder, XmfH264SecondPicture time);

            [DllImport(Lib, EntryPoint = "XmfH264Encoder_EncodeBgra")]
            public static extern int EncodeBgra(EncoderHandle encoder, IntPtr bgra, UIntPtr stride, ulong time, in RawOptions options);

            [DllImport(Lib, EntryPoint = "XmfH264Encoder_EncodeYuv")]
            public static extern int EncodeYuv(EncoderHandle encoder, XmfH264Picture picture, in XmfYuvPlanes planes, ulong time,
                in RawOptions options);

            [DllImport(Lib, EntryPoint = "XmfH264Encoder_GetPictureSize")]
            public static extern int GetPictureSize(EncoderHandle encoder, out uint width, out uint height);

            [DllImport(Lib, EntryPoint = "XmfH264Encoder_NextPacket")]
            public static extern int NextPacket(EncoderHandle encoder, ref RawPacket packet);

            [DllImport(Lib, EntryPoint = "XmfH264Encoder_IsComplete")]
            public static extern int IsComplete(EncoderHandle encoder);
        }

        /// <exception cref="XmfDecodeException">A setting is not valid, or this library has no H.264.</exception>
        public XmfH264Encoder(XmfH264EncoderConfig config)
        {
            config.StructSize = (uint)Marshal.SizeOf<XmfH264EncoderConfig>();
            this.width = config.Width;
            this.height = config.Height;
            this.handle = Ffi.New(in config);
            if (this.handle.IsInvalid)
            {
                throw new XmfDecodeException(XmfDecodeError.Argument);
            }
        }

        /// <summary>
        /// Whether the decoder has the last image with all its colors and the best quality. Otherwise, encoding the same image again makes it
        /// better.
        /// </summary>
        public bool IsComplete => XmfDecodeException.Check(Ffi.IsComplete(this.handle)) != 0;

        /// <summary>
        /// Changes the fields of <see cref="XmfH264EncoderConfig"/> with these names, for the next images. This makes no key frame.
        /// </summary>
        /// <exception cref="XmfDecodeException">A setting is not valid. Nothing changed.</exception>
        public void SetRate(uint bitrate, uint frameRate, uint maxFrameSize)
        {
            XmfDecodeException.Check(Ffi.SetRate(this.handle, bitrate, frameRate, maxFrameSize));
        }

        /// <summary>Same as <see cref="SetRate"/>, for the quality.</summary>
        /// <exception cref="XmfDecodeException">A setting is not valid. Nothing changed.</exception>
        public void SetQuality(uint minQuantizer, uint maxQuantizer)
        {
            XmfDecodeException.Check(Ffi.SetQuality(this.handle, minQuantizer, maxQuantizer));
        }

        /// <summary>
        /// Changes when the second picture of 4:4:4 is made, for the next images in BGRA. This makes no key frame, and the client does not need
        /// to know it. <see cref="XmfH264EncoderConfig.LateColors"/> chooses the first value. With <see cref="XmfH264Colors.Yuv420"/>, it has
        /// no effect.
        /// </summary>
        /// <remarks>
        /// With <see cref="XmfH264SecondPicture.Never"/>, a stream goes on without the second picture while the connection is slow.
        /// <see cref="IsComplete"/> is then only about the main picture. After another value, what changed in the meantime gets its colors.
        /// Encode the last image again for that, as for what did not fit in the bitrate.
        /// </remarks>
        /// <exception cref="XmfDecodeException">The value is unknown. Nothing changed.</exception>
        public void SetSecondPicture(XmfH264SecondPicture time)
        {
            XmfDecodeException.Check(Ffi.SetSecondPicture(this.handle, time));
        }

        /// <summary>
        /// Encodes the changes of an image. Then call <see cref="TryGetPacket"/> until it returns false: there can be no packet, or up to two with
        /// 4:4:4. If one was not taken before the next image, it is lost, and a key frame follows.
        /// </summary>
        /// <param name="bgra">Pixels of the whole image: blue, green, red, and one that is ignored.</param>
        /// <param name="stride">Bytes between the starts of two rows, at least 4 times the width.</param>
        /// <param name="time">Time of the image in nanoseconds. It must not decrease.</param>
        /// <param name="options">Null if nothing is known about the image.</param>
        /// <exception cref="XmfDecodeException">
        /// After <see cref="XmfDecodeError.Argument"/>, nothing changed. After another error, the next packet is a key frame.
        /// </exception>
        public unsafe void Encode(byte[] bgra, uint stride, ulong time, XmfH264FrameOptions options = null)
        {
            XmfVideoDecoder.CheckPixels(bgra, this.width, this.height, stride);
            fixed (byte* pixels = bgra)
            {
                this.Encode((IntPtr)pixels, stride, time, options);
            }
        }

        /// <summary>
        /// Same as <see cref="Encode(byte[], uint, ulong, XmfH264FrameOptions)"/>, for memory that is not in an array.
        /// </summary>
        public unsafe void Encode(IntPtr bgra, uint stride, ulong time, XmfH264FrameOptions options = null)
        {
            fixed (XmfArea* changed = ChangedAreas(options))
            fixed (XmfMovedArea* moved = options?.Moved)
            {
                RawOptions raw = ToRaw(options, changed, moved);
                XmfDecodeException.Check(Ffi.EncodeBgra(this.handle, bgra, (UIntPtr)stride, time, in raw));
            }
        }

        /// <summary>
        /// Encodes a picture that the application made, in the same way. Its colors must be BT.709 with the full range.
        /// </summary>
        /// <remarks>
        /// With 4:4:4, the application makes both pictures. Each main picture must be followed by the second one, unless it shows the right colors
        /// alone.
        /// </remarks>
        /// <param name="picture">Kind of the picture.</param>
        /// <param name="planes">
        /// Its size must be the one of <see cref="GetPictureSize"/>. With <see cref="XmfH264Colors.Yuv420"/>, it can also be the one of the images.
        /// </param>
        /// <param name="time">Time of the image in nanoseconds. It must not decrease.</param>
        /// <param name="options">
        /// The areas are in pixels of this picture. Those of the packets are in pixels of the image, as always.
        /// </param>
        /// <exception cref="XmfDecodeException">
        /// After <see cref="XmfDecodeError.Argument"/>, nothing changed: the planes are not valid, or there is no main picture before the second
        /// one. After another error, the next packet is a key frame.
        /// </exception>
        public unsafe void Encode(XmfH264Picture picture, XmfYuvPlanes planes, ulong time, XmfH264FrameOptions options = null)
        {
            planes.StructSize = (uint)Marshal.SizeOf<XmfYuvPlanes>();
            fixed (XmfArea* changed = ChangedAreas(options))
            fixed (XmfMovedArea* moved = options?.Moved)
            {
                RawOptions raw = ToRaw(options, changed, moved);
                XmfDecodeException.Check(Ffi.EncodeYuv(this.handle, picture, in planes, time, in raw));
            }
        }

        /// <summary>
        /// Gets the size of the pictures for <see cref="Encode(XmfH264Picture, XmfYuvPlanes, ulong, XmfH264FrameOptions)"/>: the one of the images
        /// in whole blocks.
        /// </summary>
        public void GetPictureSize(out uint width, out uint height)
        {
            XmfDecodeException.Check(Ffi.GetPictureSize(this.handle, out width, out height));
        }

        /// <summary>Gets the next packet of the last image, or returns false if there is no other one.</summary>
        public bool TryGetPacket(out XmfH264Packet packet)
        {
            packet = null;
            var raw = new RawPacket { StructSize = (uint)Marshal.SizeOf<RawPacket>() };
            if (XmfDecodeException.Check(Ffi.NextPacket(this.handle, ref raw)) == 0)
            {
                return false;
            }

            byte[] data = new byte[checked((int)raw.Size)];
            Marshal.Copy(raw.Data, data, 0, data.Length);
            var areas = new XmfArea[checked((int)raw.AreaCount)];
            int size = Marshal.SizeOf<XmfArea>();
            for (int i = 0; i < areas.Length; i++)
            {
                areas[i] = Marshal.PtrToStructure<XmfArea>(raw.Areas + i * size);
            }

            GC.KeepAlive(this);
            packet = new XmfH264Packet
            {
                Data = data,
                Picture = raw.Picture,
                IsKeyFrame = raw.IsKeyFrame != 0,
                Quantizer = raw.Quantizer,
                Areas = areas,
            };
            return true;
        }

        public void Dispose()
        {
            this.handle.Dispose();
        }

        private static XmfArea[] ChangedAreas(XmfH264FrameOptions options)
        {
            return options?.Changed?.Length == 0 ? NoArea : options?.Changed;
        }

        private static unsafe RawOptions ToRaw(XmfH264FrameOptions options, XmfArea* changed, XmfMovedArea* moved)
        {
            uint keyFrame = options?.KeyFrame == true ? KeyFrameFlag : 0;
            uint refresh = options?.Refresh == true ? RefreshFlag : 0;
            return new RawOptions
            {
                StructSize = (uint)sizeof(RawOptions),
                Flags = keyFrame | refresh,
                Changed = changed,
                ChangedCount = (UIntPtr)(options?.Changed?.Length ?? 0),
                Moved = moved,
                MovedCount = (UIntPtr)(options?.Moved?.Length ?? 0),
            };
        }
    }

    /// <summary>
    /// Draws the areas of packets, from the pictures of any decoder. It can be used from any thread, but only by one at a time.
    /// </summary>
    /// <remarks>
    /// One decoder gets the packets of both kinds. Call <see cref="XmfVideoDecoder.SetLowDelay"/> first, so that each packet gives its picture at
    /// once. The joiner keeps the last picture of each kind, since a packet has only one of them. A new stream needs a new joiner.
    /// </remarks>
    public sealed class XmfH264Joiner : IDisposable
    {
        private readonly JoinerHandle handle;

        private sealed class JoinerHandle : SafeHandleZeroOrMinusOneIsInvalid
        {
            private JoinerHandle() : base(ownsHandle: true) { }

            protected override bool ReleaseHandle()
            {
                Ffi.Free(this.handle);
                return true;
            }
        }

        private static class Ffi
        {
            private const string Lib = "xmf";

            [DllImport(Lib, EntryPoint = "XmfH264Joiner_New")]
            public static extern JoinerHandle New(XmfH264Colors colors, XmfH264MainChroma mainChroma);

            [DllImport(Lib, EntryPoint = "XmfH264Joiner_Free")]
            public static extern void Free(IntPtr joiner);

            [DllImport(Lib, EntryPoint = "XmfH264Joiner_SetThreads")]
            public static extern int SetThreads(JoinerHandle joiner, uint threads);

            [DllImport(Lib, EntryPoint = "XmfH264Joiner_TakePicture")]
            public static extern int TakePicture(JoinerHandle joiner, XmfH264Picture picture, SafeHandle decoder);

            [DllImport(Lib, EntryPoint = "XmfH264Joiner_SetPicture")]
            public static extern int SetPicture(JoinerHandle joiner, XmfH264Picture picture, in XmfYuvPlanes planes);

            [DllImport(Lib, EntryPoint = "XmfH264Joiner_ToBgra")]
            public static extern int ToBgra(JoinerHandle joiner, XmfH264Picture picture, byte[] bgra, uint width, uint height, UIntPtr stride,
                XmfArea[] areas, UIntPtr areaCount);

            [DllImport(Lib, EntryPoint = "XmfH264Joiner_ToBgra")]
            public static extern int ToBgra(JoinerHandle joiner, XmfH264Picture picture, IntPtr bgra, uint width, uint height, UIntPtr stride,
                XmfArea[] areas, UIntPtr areaCount);
        }

        /// <param name="colors">Same as for the encoder.</param>
        /// <param name="mainChroma">Not used with <see cref="XmfH264Colors.Yuv420"/>.</param>
        /// <exception cref="XmfDecodeException">An argument is not valid, or this library has no H.264.</exception>
        public XmfH264Joiner(XmfH264Colors colors, XmfH264MainChroma mainChroma = XmfH264MainChroma.Detect)
        {
            this.handle = Ffi.New(colors, mainChroma);
            if (this.handle.IsInvalid)
            {
                throw new XmfDecodeException(XmfDecodeError.Argument);
            }
        }

        /// <summary>
        /// Sets the largest number of threads that draw an image, the one of the caller included. The pixels are the same. With 1, which is the
        /// value of a new joiner, or 0, there are no other threads.
        /// </summary>
        public void SetThreads(uint threads)
        {
            XmfDecodeException.Check(Ffi.SetThreads(this.handle, threads));
        }

        /// <summary>
        /// Keeps the picture that <see cref="XmfVideoDecoder.TryGetFrame"/> gave last, without copying it. It stays valid in the joiner whatever
        /// happens to the decoder.
        /// </summary>
        /// <exception cref="XmfDecodeException">
        /// The decoder has no picture, or another codec. The joiner keeps the picture that it had.
        /// </exception>
        public void TakePicture(XmfH264Picture picture, XmfVideoDecoder decoder)
        {
            SafeHandle source = (decoder ?? throw new ArgumentNullException(nameof(decoder))).Handle;
            XmfDecodeException.Check(Ffi.TakePicture(this.handle, picture, source));
        }

        /// <summary>Copies a picture of another decoder, such as one of a graphics card.</summary>
        /// <param name="picture">The one of the packet.</param>
        /// <param name="planes">
        /// With 4:4:4, the picture must have all its blocks, without the cropping that the stream can ask for, and both kinds must have the same
        /// format.
        /// </param>
        /// <exception cref="XmfDecodeException">The planes are not valid. The joiner keeps the picture that it had.</exception>
        public void SetPicture(XmfH264Picture picture, XmfYuvPlanes planes)
        {
            planes.StructSize = (uint)Marshal.SizeOf<XmfYuvPlanes>();
            XmfDecodeException.Check(Ffi.SetPicture(this.handle, picture, in planes));
        }

        /// <summary>
        /// Draws the areas of a packet, after <see cref="TakePicture"/> or <see cref="SetPicture"/>. The other pixels stay as they are, and nothing
        /// is drawn after an error.
        /// </summary>
        /// <param name="picture">
        /// The one of the packet. <see cref="XmfH264Picture.Main"/> draws the last main picture alone, and <see cref="XmfH264Picture.Second"/> the
        /// last ones of both kinds, with all the colors.
        /// </param>
        /// <param name="bgra">Pixels of the whole image: blue, green, red, and alpha, which becomes 255.</param>
        /// <param name="width">Width of the image. It can be smaller or larger than the picture.</param>
        /// <param name="height">Height of the image.</param>
        /// <param name="stride">Bytes between the starts of two rows, at least 4 times the width.</param>
        /// <param name="areas">Parts that are outside of the image or of the picture are ignored.</param>
        /// <exception cref="XmfDecodeException">
        /// <see cref="XmfDecodeError.KeyFrameNeeded"/>: there is no such picture yet. <see cref="XmfDecodeError.Damaged"/>: the two pictures do not
        /// fit together, or the areas cover the image more than 4 times.
        /// </exception>
        public void ToBgra(XmfH264Picture picture, byte[] bgra, uint width, uint height, uint stride, XmfArea[] areas)
        {
            XmfVideoDecoder.CheckPixels(bgra, width, height, stride);
            UIntPtr count = (UIntPtr)(areas ?? throw new ArgumentNullException(nameof(areas))).Length;
            XmfDecodeException.Check(Ffi.ToBgra(this.handle, picture, bgra, width, height, (UIntPtr)stride, areas, count));
        }

        /// <summary>
        /// Same as <see cref="ToBgra(XmfH264Picture, byte[], uint, uint, uint, XmfArea[])"/>, for memory that is not in an array.
        /// </summary>
        public void ToBgra(XmfH264Picture picture, IntPtr bgra, uint width, uint height, uint stride, XmfArea[] areas)
        {
            UIntPtr count = (UIntPtr)(areas ?? throw new ArgumentNullException(nameof(areas))).Length;
            XmfDecodeException.Check(Ffi.ToBgra(this.handle, picture, bgra, width, height, (UIntPtr)stride, areas, count));
        }

        public void Dispose()
        {
            this.handle.Dispose();
        }
    }
}
