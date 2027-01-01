using Microsoft.Win32.SafeHandles;
using System;
using System.Runtime.InteropServices;

namespace Devolutions.Cadeau
{
    /// <summary>
    /// H.264 codecs of the graphics channel of the Remote Desktop Protocol (MS-RDPEGFX). The values are those of the field codecId of
    /// RDPGFX_WIRE_TO_SURFACE_PDU_1.
    /// </summary>
    public enum XmfRdpCodec : uint
    {
        /// <summary>4:2:0. The edges of colored text are blurred.</summary>
        Avc420 = 0x000B,

        /// <summary>4:4:4.</summary>
        Avc444 = 0x000E,

        /// <summary>4:4:4, with smaller messages than <see cref="Avc444"/>.</summary>
        Avc444V2 = 0x000F,
    }

    /// <summary>Part of a surface, in pixels.</summary>
    [StructLayout(LayoutKind.Sequential)]
    public struct XmfRdpRect
    {
        public uint X;

        public uint Y;

        public uint Width;

        public uint Height;

        public XmfRdpRect(uint x, uint y, uint width, uint height)
        {
            this.X = x;
            this.Y = y;
            this.Width = width;
            this.Height = height;
        }
    }

    internal static class XmfRdpPixels
    {
        /// <summary>Checks that an array has all the rows. The last one can end before the stride does.</summary>
        internal static void Check(byte[] bgra, uint width, uint height, uint stride)
        {
            if (bgra == null)
            {
                throw new ArgumentNullException(nameof(bgra));
            }

            ulong row = (ulong)width * 4;
            if (height == 0 || stride < row || (ulong)(height - 1) * stride + row > (ulong)bgra.LongLength)
            {
                throw new ArgumentException("The array is too small for the size and the stride.", nameof(bgra));
            }
        }
    }

    /// <summary>
    /// Draws the H.264 messages of a server of the Remote Desktop Protocol in a surface. Each surface needs its own client. It can be used
    /// from any thread, but only by one at a time.
    /// </summary>
    public sealed class XmfRdpClient : IDisposable
    {
        private readonly ClientHandle handle;

        private sealed class ClientHandle : SafeHandleZeroOrMinusOneIsInvalid
        {
            private ClientHandle() : base(ownsHandle: true) { }

            protected override bool ReleaseHandle()
            {
                Ffi.Free(this.handle);
                return true;
            }
        }

        private static class Ffi
        {
            private const string Lib = "xmf";

            [DllImport(Lib, EntryPoint = "XmfRdpClient_New")]
            public static extern ClientHandle New(ulong maxPixels);

            [DllImport(Lib, EntryPoint = "XmfRdpClient_Free")]
            public static extern void Free(IntPtr client);

            [DllImport(Lib, EntryPoint = "XmfRdpClient_Decode")]
            public static extern int Decode(ClientHandle client, XmfRdpCodec codec, byte[] data, UIntPtr size, byte[] bgra, uint width,
                uint height, uint stride);

            [DllImport(Lib, EntryPoint = "XmfRdpClient_Decode")]
            public static extern int Decode(ClientHandle client, XmfRdpCodec codec, IntPtr data, UIntPtr size, IntPtr bgra, uint width,
                uint height, uint stride);

            [DllImport(Lib, EntryPoint = "XmfRdpClient_GetRects")]
            public static extern UIntPtr GetRects(ClientHandle client, out IntPtr rects);

            [DllImport(Lib, EntryPoint = "XmfRdpClient_Reset")]
            public static extern int Reset(ClientHandle client);
        }

        /// <param name="maxPixels">
        /// Largest number of pixels of a picture, rounded up to blocks of 16x16. Larger ones are refused, so that a server cannot take all
        /// the memory. 0 gives the limit of H.264, 8192x4352.
        /// </param>
        public XmfRdpClient(ulong maxPixels = 0)
        {
            this.handle = Ffi.New(maxPixels);
            if (this.handle.IsInvalid)
            {
                throw new XmfDecodeException(XmfDecodeError.NoMemory);
            }
        }

        /// <summary>
        /// Decodes a message, and draws the parts that it changes. The other pixels stay as they are, and nothing is drawn after an error.
        /// </summary>
        /// <param name="codec">The field codecId of the message.</param>
        /// <param name="data">The field bitmapData.</param>
        /// <param name="bgra">Pixels of the whole surface: blue, green, red, and alpha, which becomes 255.</param>
        /// <param name="width">Width of the surface. What is outside is not drawn.</param>
        /// <param name="height">Height of the surface.</param>
        /// <param name="stride">Bytes between the starts of two rows, at least 4 times the width.</param>
        /// <exception cref="XmfDecodeException">
        /// The message is not valid. After all the errors except <see cref="XmfDecodeError.Argument"/>, the next messages fail too, until one
        /// with a key frame.
        /// </exception>
        public void Decode(XmfRdpCodec codec, byte[] data, byte[] bgra, uint width, uint height, uint stride)
        {
            if (data == null)
            {
                throw new ArgumentNullException(nameof(data));
            }

            XmfRdpPixels.Check(bgra, width, height, stride);
            XmfDecodeException.Check(Ffi.Decode(this.handle, codec, data, (UIntPtr)data.Length, bgra, width, height, stride));
        }

        /// <summary>
        /// Same as <see cref="Decode(XmfRdpCodec, byte[], byte[], uint, uint, uint)"/>, for memory that is not in an array.
        /// </summary>
        public void Decode(XmfRdpCodec codec, IntPtr data, ulong size, IntPtr bgra, uint width, uint height, uint stride)
        {
            XmfDecodeException.Check(Ffi.Decode(this.handle, codec, data, (UIntPtr)size, bgra, width, height, stride));
        }

        /// <summary>Gets the parts that the last message changed. They can overlap. There are none after an error.</summary>
        public XmfRdpRect[] GetRects()
        {
            var rects = new XmfRdpRect[(int)Ffi.GetRects(this.handle, out IntPtr first)];
            int size = Marshal.SizeOf<XmfRdpRect>();
            for (int i = 0; i < rects.Length; i++)
            {
                rects[i] = Marshal.PtrToStructure<XmfRdpRect>(first + i * size);
            }

            GC.KeepAlive(this);
            return rects;
        }

        /// <summary>Forgets all the pictures. The next message must have a key frame. This is for a new connection.</summary>
        public void Reset()
        {
            XmfDecodeException.Check(Ffi.Reset(this.handle));
        }

        public void Dispose()
        {
            this.handle.Dispose();
        }
    }

    /// <summary>Settings of an <see cref="XmfRdpServer"/>. For the numbers, 0 is the usual value.</summary>
    [StructLayout(LayoutKind.Sequential)]
    public struct XmfRdpServerConfig
    {
        internal uint StructSize;

        /// <summary>The client must accept it.</summary>
        public XmfRdpCodec Codec;

        /// <summary>Width of the surface in pixels.</summary>
        public uint Width;

        /// <summary>Height of the surface in pixels.</summary>
        public uint Height;

        /// <summary>
        /// Quality of all the pictures, from 1 (best) to 51, or 0 for 24. It is ignored if there is a <see cref="Bitrate"/>.
        /// </summary>
        public uint Quantizer;

        /// <summary>Bits per second, or 0 to use the quantizer. Pictures are left out when they need too many.</summary>
        public uint Bitrate;

        /// <summary>Expected number of pictures per second, for the bitrate. 0 is the same as 30.</summary>
        public uint FrameRate;

        /// <summary>Largest number of threads that encode a picture, the one of the caller included. 0 is the same as 1.</summary>
        public uint Threads;

        private uint lateAuxiliaryView;

        /// <summary>
        /// With 4:4:4, a message can have a second view for the details of the colors. If this is set, large changes are sent without it, and
        /// <see cref="XmfRdpServer.Refine"/> sends it later. Colored text is blurred until then, but what moves needs less time and fewer
        /// bits.
        /// </summary>
        public bool LateAuxiliaryView
        {
            get => this.lateAuxiliaryView != 0;
            set => this.lateAuxiliaryView = value ? 1u : 0u;
        }
    }

    /// <summary>Message of an <see cref="XmfRdpServer"/> for the client.</summary>
    public sealed class XmfRdpMessage
    {
        /// <summary>The field bitmapData of an RDPGFX_WIRE_TO_SURFACE_PDU_1.</summary>
        public byte[] Data { get; internal set; }

        /// <summary>The part of the surface that has all the changes, for the field destRect.</summary>
        public XmfRdpRect Bounds { get; internal set; }

        /// <summary>Whether a client can decode it without the messages before. It then has the whole surface.</summary>
        public bool IsKeyFrame { get; internal set; }
    }

    /// <summary>
    /// Encodes the changes of a surface for a client of the Remote Desktop Protocol. Each surface needs its own server. It can be used from
    /// any thread, but only by one at a time.
    /// </summary>
    /// <remarks>
    /// The client must get all the messages, in their order. When it is too slow, call
    /// <see cref="Encode(byte[], uint, XmfRdpRect[], ulong)"/> less often: a message has all the changes since the one before.
    /// </remarks>
    public sealed class XmfRdpServer : IDisposable
    {
        private readonly ServerHandle handle;

        private readonly uint width;

        private readonly uint height;

        private sealed class ServerHandle : SafeHandleZeroOrMinusOneIsInvalid
        {
            private ServerHandle() : base(ownsHandle: true) { }

            protected override bool ReleaseHandle()
            {
                Ffi.Free(this.handle);
                return true;
            }
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct RawMessage
        {
            public uint StructSize;
            public uint IsKeyFrame;
            public IntPtr Data;
            public UIntPtr Size;
            public XmfRdpRect Bounds;
        }

        private static class Ffi
        {
            private const string Lib = "xmf";

            [DllImport(Lib, EntryPoint = "XmfRdpServer_New")]
            public static extern ServerHandle New(in XmfRdpServerConfig config);

            [DllImport(Lib, EntryPoint = "XmfRdpServer_Free")]
            public static extern void Free(IntPtr server);

            [DllImport(Lib, EntryPoint = "XmfRdpServer_Encode")]
            public static extern int Encode(ServerHandle server, byte[] bgra, uint stride, XmfRdpRect[] changed, UIntPtr changedCount,
                ulong time, ref RawMessage message);

            [DllImport(Lib, EntryPoint = "XmfRdpServer_Encode")]
            public static extern int Encode(ServerHandle server, IntPtr bgra, uint stride, XmfRdpRect[] changed, UIntPtr changedCount,
                ulong time, ref RawMessage message);

            [DllImport(Lib, EntryPoint = "XmfRdpServer_Refine")]
            public static extern int Refine(ServerHandle server, ulong time, ref RawMessage message);

            [DllImport(Lib, EntryPoint = "XmfRdpServer_CanRefine")]
            public static extern int CanRefine(ServerHandle server);

            [DllImport(Lib, EntryPoint = "XmfRdpServer_RequestKeyFrame")]
            public static extern int RequestKeyFrame(ServerHandle server);
        }

        /// <exception cref="XmfDecodeException">A setting is not valid, or there is not enough memory.</exception>
        public XmfRdpServer(XmfRdpServerConfig config)
        {
            config.StructSize = (uint)Marshal.SizeOf<XmfRdpServerConfig>();
            this.width = config.Width;
            this.height = config.Height;
            this.handle = Ffi.New(in config);
            if (this.handle.IsInvalid)
            {
                throw new XmfDecodeException(XmfDecodeError.Argument);
            }
        }

        /// <summary>Whether <see cref="Refine"/> has something to send.</summary>
        public bool CanRefine => Ffi.CanRefine(this.handle) != 0;

        /// <summary>Encodes the changes of the surface.</summary>
        /// <param name="bgra">Pixels of the whole surface: blue, green, red, and one that is ignored.</param>
        /// <param name="stride">Bytes between the starts of two rows, at least 4 times the width.</param>
        /// <param name="changed">
        /// Parts that can be different from the last call. They can overlap, or be larger than the changes, since they are compared with the
        /// last picture. The first call ignores them, and encodes the whole surface.
        /// </param>
        /// <param name="time">Time of the picture in nanoseconds. It must increase.</param>
        /// <returns>
        /// The message, or null if there is nothing to send: nothing changed, or the picture was left out for the bitrate. Its changes are then
        /// in the next message.
        /// </returns>
        public XmfRdpMessage Encode(byte[] bgra, uint stride, XmfRdpRect[] changed, ulong time)
        {
            XmfRdpPixels.Check(bgra, this.width, this.height, stride);
            RawMessage message = NewMessage();
            int result = Ffi.Encode(this.handle, bgra, stride, changed, (UIntPtr)(changed?.Length ?? 0), time, ref message);
            return this.Copy(result, message);
        }

        /// <summary>
        /// Same as <see cref="Encode(byte[], uint, XmfRdpRect[], ulong)"/>, for memory that is not in an array.
        /// </summary>
        public XmfRdpMessage Encode(IntPtr bgra, uint stride, XmfRdpRect[] changed, ulong time)
        {
            RawMessage message = NewMessage();
            int result = Ffi.Encode(this.handle, bgra, stride, changed, (UIntPtr)(changed?.Length ?? 0), time, ref message);
            return this.Copy(result, message);
        }

        /// <summary>
        /// Encodes what the messages before left out. Call it when the surface did not change for a short time, and from time to time if it
        /// never stops.
        /// </summary>
        /// <returns>The message, or null if there is nothing to send.</returns>
        public XmfRdpMessage Refine(ulong time)
        {
            RawMessage message = NewMessage();
            return this.Copy(Ffi.Refine(this.handle, time, ref message), message);
        }

        /// <summary>Makes the next message a key frame with the whole surface, for a client that is new or that lost messages.</summary>
        public void RequestKeyFrame()
        {
            XmfDecodeException.Check(Ffi.RequestKeyFrame(this.handle));
        }

        public void Dispose()
        {
            this.handle.Dispose();
        }

        private static RawMessage NewMessage()
        {
            return new RawMessage { StructSize = (uint)Marshal.SizeOf<RawMessage>() };
        }

        private XmfRdpMessage Copy(int result, RawMessage message)
        {
            if (XmfDecodeException.Check(result) == 0)
            {
                return null;
            }

            byte[] data = new byte[checked((int)message.Size)];
            Marshal.Copy(message.Data, data, 0, data.Length);
            GC.KeepAlive(this);
            return new XmfRdpMessage { Data = data, Bounds = message.Bounds, IsKeyFrame = message.IsKeyFrame != 0 };
        }
    }

    /// <summary>
    /// Decodes the H.264 samples of the channels for videos (MS-RDPEVOR) and cameras (MS-RDPECAM) of the Remote Desktop Protocol. Each sample
    /// gives its picture at once. A decoder can be used from any thread, but only by one at a time.
    /// </summary>
    public sealed class XmfRdpVideoDecoder : IDisposable
    {
        private readonly DecoderHandle handle;

        private sealed class DecoderHandle : SafeHandleZeroOrMinusOneIsInvalid
        {
            private DecoderHandle() : base(ownsHandle: true) { }

            protected override bool ReleaseHandle()
            {
                Ffi.Free(this.handle);
                return true;
            }
        }

        private static class Ffi
        {
            private const string Lib = "xmf";

            [DllImport(Lib, EntryPoint = "XmfRdpVideoDecoder_New")]
            public static extern DecoderHandle New(ulong maxPixels);

            [DllImport(Lib, EntryPoint = "XmfRdpVideoDecoder_Free")]
            public static extern void Free(IntPtr decoder);

            [DllImport(Lib, EntryPoint = "XmfRdpVideoDecoder_Decode")]
            public static extern int Decode(DecoderHandle decoder, byte[] data, UIntPtr size, out uint width, out uint height);

            [DllImport(Lib, EntryPoint = "XmfRdpVideoDecoder_ToBgra")]
            public static extern int ToBgra(DecoderHandle decoder, byte[] bgra, uint width, uint height, uint stride);

            [DllImport(Lib, EntryPoint = "XmfRdpVideoDecoder_ToBgra")]
            public static extern int ToBgra(DecoderHandle decoder, IntPtr bgra, uint width, uint height, uint stride);

            [DllImport(Lib, EntryPoint = "XmfRdp_GetParameterSets")]
            public static extern UIntPtr GetParameterSets(byte[] data, UIntPtr size, byte[] sets, UIntPtr capacity);
        }

        /// <param name="maxPixels">
        /// Same as for <see cref="XmfRdpClient.XmfRdpClient(ulong)"/>. The videos of MS-RDPEVOR have at most 1920x1088.
        /// </param>
        public XmfRdpVideoDecoder(ulong maxPixels = 0)
        {
            this.handle = Ffi.New(maxPixels);
            if (this.handle.IsInvalid)
            {
                throw new XmfDecodeException(XmfDecodeError.NoMemory);
            }
        }

        /// <summary>Width of the last picture, or 0.</summary>
        public uint Width { get; private set; }

        /// <summary>Height of the last picture, or 0.</summary>
        public uint Height { get; private set; }

        /// <summary>
        /// Decodes a sample with start codes. For MS-RDPEVOR, first give it the field pExtraData, which has no picture.
        /// </summary>
        /// <returns>Whether the sample has a picture.</returns>
        /// <exception cref="XmfDecodeException">
        /// After <see cref="XmfDecodeError.KeyFrameNeeded"/> and <see cref="XmfDecodeError.Damaged"/>, ask the server for a key frame.
        /// </exception>
        public bool Decode(byte[] data)
        {
            if (data == null)
            {
                throw new ArgumentNullException(nameof(data));
            }

            (this.Width, this.Height) = (0, 0);
            if (XmfDecodeException.Check(Ffi.Decode(this.handle, data, (UIntPtr)data.Length, out uint width, out uint height)) == 0)
            {
                return false;
            }

            (this.Width, this.Height) = (width, height);
            return true;
        }

        /// <summary>
        /// Converts the last picture to 4 bytes per pixel: blue, green, red, and 255. There is nothing between the rows. If the stream does
        /// not tell its colors, they are those of BT.601, as MS-RDPEVOR requires.
        /// </summary>
        /// <exception cref="XmfDecodeException">There is no picture.</exception>
        public byte[] ToBgra()
        {
            byte[] bgra = new byte[checked(this.Width * 4 * this.Height)];
            XmfDecodeException.Check(Ffi.ToBgra(this.handle, bgra, this.Width, this.Height, this.Width * 4));
            return bgra;
        }

        /// <summary>Same as <see cref="ToBgra()"/>, for memory with a row every <paramref name="stride"/> bytes.</summary>
        /// <param name="bgra">Memory for all the rows.</param>
        /// <param name="stride">Bytes between the starts of two rows, at least 4 times the width.</param>
        /// <exception cref="XmfDecodeException">There is no picture, or the stride is too small.</exception>
        public void ToBgra(IntPtr bgra, uint stride)
        {
            XmfDecodeException.Check(Ffi.ToBgra(this.handle, bgra, this.Width, this.Height, stride));
        }

        /// <summary>
        /// Copies the parameter sets of an H.264 key frame with start codes, which a server gives in the field pExtraData of MS-RDPEVOR.
        /// </summary>
        /// <returns>They are empty if there are none.</returns>
        public static byte[] GetParameterSets(byte[] keyFrame)
        {
            if (keyFrame == null)
            {
                throw new ArgumentNullException(nameof(keyFrame));
            }

            var size = (UIntPtr)keyFrame.Length;
            byte[] sets = new byte[(int)Ffi.GetParameterSets(keyFrame, size, null, UIntPtr.Zero)];
            Ffi.GetParameterSets(keyFrame, size, sets, (UIntPtr)sets.Length);
            return sets;
        }

        public void Dispose()
        {
            this.handle.Dispose();
        }
    }
}
