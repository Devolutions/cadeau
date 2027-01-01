using Microsoft.Win32.SafeHandles;
using System;
using System.Runtime.InteropServices;

namespace Devolutions.Cadeau
{
    public enum XmfDecodeError
    {
        None = 0,
        Argument = -1101,

        /// <summary>The packet is damaged, or it is of another codec.</summary>
        Damaged = -1102,

        /// <summary>The stream uses something that the decoder does not have.</summary>
        Unsupported = -1103,

        /// <summary>The picture needs others that were not decoded. Continue with the next key frame.</summary>
        KeyFrameNeeded = -1104,

        /// <summary>The picture has more than 2^28 pixels, or the headers of the sound ask for too much memory.</summary>
        TooLarge = -1105,
        NoMemory = -1106,
        Internal = -1107,
    }

    public class XmfDecodeException : Exception
    {
        public XmfDecodeError Error { get; }

        public XmfDecodeException(XmfDecodeError error)
            : base($"Decoding error: {error}")
        {
            this.Error = error;
        }

        internal static int Check(int result)
        {
            return result >= 0 ? result : throw new XmfDecodeException((XmfDecodeError)result);
        }
    }

    /// <summary>Codecs of <see cref="XmfVideoDecoder"/>. They have the same values in <see cref="XmfWebMCodec"/>.</summary>
    public enum XmfVideoCodec : uint
    {
        VP8 = 1,

        /// <summary>8, 10 or 12 bits, with any size of U and V.</summary>
        VP9 = 2,

        /// <summary>8 or 10 bits, with 4:2:0, 4:4:4 or without colors.</summary>
        AV1 = 3,

        /// <summary>8 bits and 4:2:0, without interlaced pictures.</summary>
        H264 = 10,
    }

    /// <summary>Size of the planes U and V, rounded up.</summary>
    public enum XmfChromaFormat : uint
    {
        /// <summary>There is no U or V.</summary>
        Monochrome = 0,

        /// <summary>4:2:0: half the width and half the height.</summary>
        I420 = 1,

        /// <summary>4:2:2: half the width.</summary>
        I422 = 2,

        /// <summary>4:4:0: half the height.</summary>
        I440 = 3,

        /// <summary>4:4:4: the size of Y.</summary>
        I444 = 4,
    }

    /// <summary>
    /// Decoded picture. Its planes belong to the decoder, and are valid until the next call to it, except
    /// <see cref="XmfVideoDecoder.ToBgra()"/>.
    /// </summary>
    [StructLayout(LayoutKind.Sequential)]
    public struct XmfVideoFrame
    {
        internal uint StructSize;

        /// <summary>Width in pixels. It can change from one picture to the next.</summary>
        public uint Width;

        public uint Height;

        /// <summary>8, 10 or 12. Above 8, each sample is a <see cref="ushort"/>.</summary>
        public uint BitDepth;

        public XmfChromaFormat ChromaFormat;

        /// <summary>Colors, from the stream or from the file: a code of ITU-T H.273, where 2 means unknown.</summary>
        public uint ColorMatrix;

        internal uint ColorRange;

        private uint reserved;

        /// <summary>The one given to <see cref="XmfVideoDecoder.Decode(byte[], ulong)"/>.</summary>
        public ulong Time;

        public IntPtr Y;

        /// <summary>Zero without colors.</summary>
        public IntPtr U;

        /// <summary>Zero without colors.</summary>
        public IntPtr V;

        /// <summary>Bytes between the starts of two rows of Y.</summary>
        public UIntPtr StrideY;

        public UIntPtr StrideU;

        public UIntPtr StrideV;

        /// <summary>
        /// Alpha of each pixel, with the size and the bits of Y, or zero if the picture is opaque. 0 is transparent, and the largest
        /// value is opaque. The colors are not multiplied by it.
        /// </summary>
        public IntPtr Alpha;

        public UIntPtr StrideAlpha;

        /// <summary>Whether the samples use the full range, or null if it is unknown.</summary>
        public bool? IsFullRange => this.ColorRange == 0 ? (bool?)null : this.ColorRange == 2;
    }

    /// <summary>Part of an image, in pixels.</summary>
    [StructLayout(LayoutKind.Sequential)]
    public struct XmfArea
    {
        public uint X;

        public uint Y;

        public uint Width;

        public uint Height;

        public XmfArea(uint x, uint y, uint width, uint height)
        {
            this.X = x;
            this.Y = y;
            this.Width = width;
            this.Height = height;
        }
    }

    /// <summary>
    /// Formats of <see cref="XmfYuvPlanes"/>. Both have 8 bits for each sample, and a sample of U and V for 2x2 pixels.
    /// </summary>
    public enum XmfYuvFormat : uint
    {
        /// <summary>Y, U and V.</summary>
        I420 = 1,

        /// <summary>Y, then a plane with U and V that alternate. Decoders of graphics cards usually give this.</summary>
        NV12 = 2,
    }

    /// <summary>Samples of a picture. The size of U and V is half of that of Y, rounded up.</summary>
    [StructLayout(LayoutKind.Sequential)]
    public struct XmfYuvPlanes
    {
        internal uint StructSize;

        public XmfYuvFormat Format;

        /// <summary>Width in pixels.</summary>
        public uint Width;

        /// <summary>Height in pixels.</summary>
        public uint Height;

        public IntPtr Y;

        /// <summary>With <see cref="XmfYuvFormat.NV12"/>, this plane has U and V.</summary>
        public IntPtr U;

        /// <summary>Not used with <see cref="XmfYuvFormat.NV12"/>.</summary>
        public IntPtr V;

        /// <summary>Bytes between the starts of two rows of Y.</summary>
        public UIntPtr StrideY;

        public UIntPtr StrideU;

        public UIntPtr StrideV;
    }

    /// <summary>
    /// Decodes the frames of a video track, such as those of <see cref="XmfWebMReader"/>. A decoder can be used from any thread,
    /// but only by one at a time.
    /// </summary>
    /// <remarks>
    /// After an error, the decoder can still be used. The next pictures are usually wrong or missing until a key frame.
    /// </remarks>
    public sealed class XmfVideoDecoder : IDisposable
    {
        private readonly DecoderHandle handle;

        private uint width;

        private uint height;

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

            [DllImport(Lib, EntryPoint = "XmfVideoDecoder_New")]
            public static extern DecoderHandle New(uint codec, uint threads);

            [DllImport(Lib, EntryPoint = "XmfVideoDecoder_Free")]
            public static extern void Free(IntPtr decoder);

            [DllImport(Lib, EntryPoint = "XmfVideoDecoder_SetCodecPrivate")]
            public static extern int SetCodecPrivate(DecoderHandle decoder, byte[] data, UIntPtr size);

            [DllImport(Lib, EntryPoint = "XmfVideoDecoder_SetColors")]
            public static extern int SetColors(DecoderHandle decoder, uint matrix, uint range);

            [DllImport(Lib, EntryPoint = "XmfVideoDecoder_Decode")]
            public static extern int Decode(DecoderHandle decoder, byte[] data, UIntPtr size, ulong time);

            [DllImport(Lib, EntryPoint = "XmfVideoDecoder_DecodeWithAlpha")]
            public static extern int DecodeWithAlpha(DecoderHandle decoder, byte[] data, UIntPtr size, byte[] alpha, UIntPtr alphaSize, ulong time);

            [DllImport(Lib, EntryPoint = "XmfVideoDecoder_DecodeWithAlpha")]
            public static extern int DecodeWithAlpha(DecoderHandle decoder, IntPtr data, UIntPtr size, IntPtr alpha, UIntPtr alphaSize, ulong time);

            [DllImport(Lib, EntryPoint = "XmfVideoDecoder_NextFrame")]
            public static extern int NextFrame(DecoderHandle decoder, ref XmfVideoFrame frame);

            [DllImport(Lib, EntryPoint = "XmfVideoDecoder_Flush")]
            public static extern int Flush(DecoderHandle decoder);

            [DllImport(Lib, EntryPoint = "XmfVideoDecoder_Reset")]
            public static extern int Reset(DecoderHandle decoder);

            [DllImport(Lib, EntryPoint = "XmfVideoDecoder_ToBgra")]
            public static extern int ToBgra(DecoderHandle decoder, byte[] bgra, uint width, uint height, uint stride);

            [DllImport(Lib, EntryPoint = "XmfVideoDecoder_ToBgra")]
            public static extern int ToBgra(DecoderHandle decoder, IntPtr bgra, uint width, uint height, uint stride);

            [DllImport(Lib, EntryPoint = "XmfVideoDecoder_ToBgraAreas")]
            public static extern int ToBgraAreas(DecoderHandle decoder, byte[] bgra, uint width, uint height, uint stride, XmfArea[] areas,
                UIntPtr areaCount);

            [DllImport(Lib, EntryPoint = "XmfVideoDecoder_ToBgraAreas")]
            public static extern int ToBgraAreas(DecoderHandle decoder, IntPtr bgra, uint width, uint height, uint stride, XmfArea[] areas,
                UIntPtr areaCount);

            [DllImport(Lib, EntryPoint = "XmfVideoDecoder_SetLowDelay")]
            public static extern int SetLowDelay(DecoderHandle decoder, uint enabled);

            [DllImport(Lib, EntryPoint = "XmfVideoDecoder_GetCodedPlanes")]
            public static extern int GetCodedPlanes(DecoderHandle decoder, ref XmfYuvPlanes planes);
        }

        /// <summary>For the functions of other classes.</summary>
        internal SafeHandle Handle => this.handle;

        /// <summary>Creates a decoder.</summary>
        /// <param name="codec">Codec of the packets.</param>
        /// <param name="threads">
        /// Largest number of threads. 2 is a good value for AV1. VP8 and VP9 only use more than one for large pictures, and H.264
        /// never does.
        /// </param>
        /// <exception cref="NotSupportedException">There is no decoder for this codec.</exception>
        public XmfVideoDecoder(XmfVideoCodec codec, uint threads = 1)
        {
            this.handle = Ffi.New((uint)codec, threads);
            if (this.handle == null || this.handle.IsInvalid)
            {
                throw new NotSupportedException($"There is no decoder for {codec}");
            }
        }

        /// <summary>Creates a decoder for a track, with its private data and its colors.</summary>
        /// <exception cref="NotSupportedException">There is no decoder for this track.</exception>
        /// <exception cref="XmfDecodeException">The private data is damaged.</exception>
        public XmfVideoDecoder(XmfWebMTrack track, uint threads = 1)
            : this((XmfVideoCodec)(track ?? throw new ArgumentNullException(nameof(track))).Codec, threads)
        {
            try
            {
                this.SetCodecPrivate(track.CodecPrivate);
                if (track.Colors is XmfWebMColors colors)
                {
                    this.SetColors(colors.Matrix, colors.IsFullRange);
                }
            }
            catch
            {
                this.handle.Dispose();
                throw;
            }
        }

        /// <summary>
        /// Gives the private data of the track, which can be null. Only H.264 needs it: this is then the content of the "avcC" box,
        /// and the packets have sizes instead of start codes. Without it, they have start codes. For H.264, this also does the
        /// same as <see cref="Reset"/>.
        /// </summary>
        /// <exception cref="XmfDecodeException">The data is damaged.</exception>
        public void SetCodecPrivate(byte[] data)
        {
            data = data ?? Array.Empty<byte>();
            XmfDecodeException.Check(Ffi.SetCodecPrivate(this.handle, data, (UIntPtr)data.Length));
        }

        /// <summary>
        /// Gives the colors that the file tells. They are only used when the matrix is unknown in the stream, which is always so
        /// for VP8.
        /// </summary>
        /// <remarks>
        /// When neither tells the matrix, <see cref="ToBgra()"/> uses BT.709. When neither tells the range, it uses the full one.
        /// This is right for the files of <see cref="XmfRecorder"/>. VP8 files of other programs often have the matrix of BT.601
        /// and the studio range: give 6 and false for them.
        /// </remarks>
        /// <param name="matrix">Code of ITU-T H.273, where 2 means unknown.</param>
        /// <param name="isFullRange">Whether the samples use the full range, or null if it is unknown.</param>
        public void SetColors(uint matrix, bool? isFullRange)
        {
            uint range = isFullRange == null ? 0u : isFullRange.Value ? 2u : 1u;
            XmfDecodeException.Check(Ffi.SetColors(this.handle, matrix, range));
        }

        /// <summary>
        /// Makes H.264 give each picture right after its packet, as remote desktops and calls need. Without this, a stream that does not say
        /// that its pictures are in order makes the decoder wait for up to 16 others. If they are not in order, they now come in the order of
        /// the packets.
        /// </summary>
        /// <remarks>
        /// For H.264, this also does the same as <see cref="Reset"/>, so call it before the first packet. The other codecs never wait.
        /// </remarks>
        public void SetLowDelay(bool isEnabled)
        {
            XmfDecodeException.Check(Ffi.SetLowDelay(this.handle, isEnabled ? 1u : 0u));
        }

        /// <summary>
        /// Decodes a packet, which has the data of one picture and cannot be empty. Then call <see cref="TryGetFrame"/> until it
        /// returns false: pictures that were not taken are lost at the next packet.
        /// </summary>
        /// <param name="data">Encoded data.</param>
        /// <param name="time">
        /// Any number for the picture, usually its time in nanoseconds. With H.264, pictures can come in another order than the
        /// packets, and then have their times in increasing order.
        /// </param>
        /// <exception cref="XmfDecodeException">
        /// The packet cannot be decoded. With H.264, there can also be earlier pictures to take.
        /// </exception>
        public void Decode(byte[] data, ulong time)
        {
            if (data == null)
            {
                throw new ArgumentNullException(nameof(data));
            }

            XmfDecodeException.Check(Ffi.Decode(this.handle, data, (UIntPtr)data.Length, time));
        }

        /// <summary>
        /// Same as <see cref="Decode(byte[], ulong)"/>, with the transparency of the picture. Only VP8 and VP9 have it.
        /// </summary>
        /// <param name="alpha">Another packet of the same codec, whose Y plane is the alpha. Null gives an opaque picture.</param>
        /// <exception cref="XmfDecodeException">
        /// A packet cannot be decoded, or the transparency has another size than the picture. There is no picture then.
        /// </exception>
        public void Decode(byte[] data, byte[] alpha, ulong time)
        {
            if (data == null)
            {
                throw new ArgumentNullException(nameof(data));
            }

            UIntPtr alphaSize = (UIntPtr)(alpha?.Length ?? 0);
            XmfDecodeException.Check(Ffi.DecodeWithAlpha(this.handle, data, (UIntPtr)data.Length, alpha, alphaSize, time));
        }

        /// <summary>
        /// Decodes a frame of <see cref="XmfWebMReader"/> with its transparency, if there is some. The frame must be of the right track.
        /// </summary>
        /// <exception cref="XmfDecodeException">The frame cannot be decoded.</exception>
        public void Decode(in XmfWebMFrame frame)
        {
            XmfDecodeException.Check(Ffi.DecodeWithAlpha(this.handle, frame.Data, frame.Size, frame.Alpha, frame.AlphaSize, frame.Time));
        }

        /// <summary>
        /// Gets the next picture. A packet usually gives one, but it can also give none, or several with H.264.
        /// </summary>
        public bool TryGetFrame(out XmfVideoFrame frame)
        {
            frame = new XmfVideoFrame { StructSize = (uint)Marshal.SizeOf<XmfVideoFrame>() };
            if (XmfDecodeException.Check(Ffi.NextFrame(this.handle, ref frame)) == 0)
            {
                return false;
            }

            (this.width, this.height) = (frame.Width, frame.Height);
            return true;
        }

        /// <summary>
        /// Tells that there are no more packets. Then call <see cref="TryGetFrame"/> until it returns false. With H.264, the last
        /// pictures can wait for this. Call <see cref="Reset"/> before decoding again.
        /// </summary>
        public void Flush()
        {
            XmfDecodeException.Check(Ffi.Flush(this.handle));
        }

        /// <summary>
        /// Forgets all the pictures. Call it after a seek. The next packet must be a key frame. The private data and the colors
        /// stay.
        /// </summary>
        public void Reset()
        {
            XmfDecodeException.Check(Ffi.Reset(this.handle));
        }

        /// <summary>
        /// Converts the picture that <see cref="TryGetFrame"/> gave last to 4 bytes per pixel: blue, green, red, and alpha, which is
        /// 255 for an opaque picture. There is nothing between the rows.
        /// </summary>
        /// <remarks>Videos with a high dynamic range look pale, since nothing adapts them to a usual screen.</remarks>
        /// <exception cref="XmfDecodeException">There is no picture, or it has an uncommon matrix.</exception>
        public byte[] ToBgra()
        {
            byte[] bgra = new byte[checked(this.width * 4 * this.height)];
            XmfDecodeException.Check(Ffi.ToBgra(this.handle, bgra, this.width, this.height, this.width * 4));
            return bgra;
        }

        /// <summary>Same as <see cref="ToBgra()"/>, for memory with a row every <paramref name="stride"/> bytes.</summary>
        /// <param name="bgra">Memory for all the rows.</param>
        /// <param name="width">Width of the picture.</param>
        /// <param name="height">Height of the picture.</param>
        /// <param name="stride">Bytes between the starts of two rows, at least 4 times the width.</param>
        /// <exception cref="XmfDecodeException">
        /// There is no picture, it has another size, or it has an uncommon matrix.
        /// </exception>
        public void ToBgra(IntPtr bgra, uint width, uint height, uint stride)
        {
            XmfDecodeException.Check(Ffi.ToBgra(this.handle, bgra, width, height, stride));
        }

        /// <summary>
        /// Same as <see cref="ToBgra(IntPtr, uint, uint, uint)"/>, only for some areas. The other pixels stay as they are, and nothing is drawn
        /// after an error.
        /// </summary>
        /// <param name="bgra">Pixels of the whole image.</param>
        /// <param name="width">Width of the image. It can be smaller or larger than the picture.</param>
        /// <param name="height">Height of the image.</param>
        /// <param name="stride">Bytes between the starts of two rows, at least 4 times the width.</param>
        /// <param name="areas">Parts that are outside of the image or of the picture are ignored.</param>
        /// <exception cref="XmfDecodeException">
        /// There is no picture, it has an uncommon matrix, or the areas cover the image more than 4 times.
        /// </exception>
        public void ToBgra(byte[] bgra, uint width, uint height, uint stride, XmfArea[] areas)
        {
            CheckPixels(bgra, width, height, stride);
            UIntPtr count = (UIntPtr)(areas ?? throw new ArgumentNullException(nameof(areas))).Length;
            XmfDecodeException.Check(Ffi.ToBgraAreas(this.handle, bgra, width, height, stride, areas, count));
        }

        /// <summary>
        /// Same as <see cref="ToBgra(byte[], uint, uint, uint, XmfArea[])"/>, for memory that is not in an array.
        /// </summary>
        public void ToBgra(IntPtr bgra, uint width, uint height, uint stride, XmfArea[] areas)
        {
            UIntPtr count = (UIntPtr)(areas ?? throw new ArgumentNullException(nameof(areas))).Length;
            XmfDecodeException.Check(Ffi.ToBgraAreas(this.handle, bgra, width, height, stride, areas, count));
        }

        /// <summary>
        /// Gets the samples of the H.264 picture that <see cref="TryGetFrame"/> gave last, with the columns and the rows at the edges that the
        /// stream hides. They are valid as long as those of <see cref="XmfVideoFrame"/>.
        /// </summary>
        /// <remarks>
        /// Two pictures that have the colors of 4:4:4 together can have samples there: see <see cref="XmfH264Joiner"/>.
        /// </remarks>
        /// <exception cref="XmfDecodeException">There is no picture, or it has another codec.</exception>
        public XmfYuvPlanes GetCodedPlanes()
        {
            var planes = new XmfYuvPlanes { StructSize = (uint)Marshal.SizeOf<XmfYuvPlanes>() };
            XmfDecodeException.Check(Ffi.GetCodedPlanes(this.handle, ref planes));
            return planes;
        }

        public void Dispose()
        {
            this.handle.Dispose();
        }

        /// <summary>Checks that an array has all the rows. The last one can end before the stride does.</summary>
        internal static void CheckPixels(byte[] bgra, uint width, uint height, uint stride)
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
}
