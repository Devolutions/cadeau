using Microsoft.Win32.SafeHandles;
using System;
using System.Runtime.InteropServices;

namespace Devolutions.Cadeau
{
    public enum XmfVpxEncoderPreset
    {
        Default = 0,

        /// <summary>For real time: faster, with a lower quality.</summary>
        Sane = 1,

        /// <summary>The fastest one.</summary>
        BestPerformance = 2,
    }

    /// <summary>Settings of an <see cref="XmfVpxEncoder"/>. The width, the height, the bitrate and the timebase are required.</summary>
    [StructLayout(LayoutKind.Sequential)]
    public struct XmfVpxEncoderConfig
    {
        public XmfVpxCodec Codec;

        public uint Width;

        public uint Height;

        /// <summary>In kbit/s.</summary>
        public uint Bitrate;

        /// <summary>The unit of the times is this number of seconds, divided by <see cref="TimebaseDenominator"/>.</summary>
        public int TimebaseNumerator;

        public int TimebaseDenominator;

        /// <summary>From 1 to 8. VP8 only uses one.</summary>
        public uint Threads;

        public XmfVpxEncoderPreset Preset;
    }

    /// <summary>Other settings of an <see cref="XmfVpxEncoder"/>. Those that are null keep their usual value.</summary>
    public sealed class XmfVpxEncoderOptions
    {
        /// <summary>Lowest quantizer, from 0 for the best quality to 63.</summary>
        public int? MinQuantizer { get; set; }

        /// <summary>Highest quantizer. Lower values keep images sharp when the bitrate is low, and give a larger output.</summary>
        public int? MaxQuantizer { get; set; }

        /// <summary>
        /// Format of the images to encode: <see cref="XmfVpxImageFormat.I420"/>, which is the usual one, or
        /// <see cref="XmfVpxImageFormat.I444"/> with VP9.
        /// </summary>
        /// <remarks>
        /// <see cref="XmfVpxImageFormat.I444"/> keeps the colors of small text. In exchange, encoding and decoding take about half
        /// more time, and the output is larger. Players decode such videos without the graphics card, and Safari probably does not
        /// play them.
        /// </remarks>
        public XmfVpxImageFormat? ImageFormat { get; set; }

        /// <summary>Whether to encode the alpha of the images too. It is ignored by default.</summary>
        /// <remarks>
        /// Images in BGRA are then the only ones that can be encoded, and their colors must not be multiplied by the alpha. The
        /// bitrate and the other quantizers are for the colors only. This needs a second encoder: an image of
        /// 1280x720 usually takes 1 to 5 ms more, and the memory increases by 10 bytes per pixel for VP8, and by 20 for VP9.
        /// Chrome, Edge and Firefox show the transparency. Safari shows the videos as opaque: WebKit only got the
        /// transparency in November 2026.
        /// </remarks>
        public XmfVpxTransparency Transparency { get; set; }

        /// <summary>
        /// Quantizer of the transparency, from 0 for the best quality to 63. It is the same for all the frames, and usually 12,
        /// where no difference is visible at the edges. 0 is lossless with VP9.
        /// </summary>
        public int? AlphaQuantizer { get; set; }
    }

    public enum XmfVpxTransparency
    {
        /// <summary>The alpha is ignored.</summary>
        Opaque = 0,

        /// <summary>Leaves the colors as they are, even where nobody sees them.</summary>
        Transparent = 1,

        /// <summary>
        /// Makes the colors of the areas where the alpha is 0 black. The output is smaller if these colors are complex, such as a
        /// part of a photo. Otherwise this gains nothing.
        /// </summary>
        TransparentFlat = 2,
    }

    /// <summary>A frame that <see cref="XmfVpxEncoder"/> made.</summary>
    public sealed class XmfVpxEncodedFrame
    {
        internal XmfVpxEncodedFrame(byte[] data, byte[] alpha, bool isKeyFrame)
        {
            this.Data = data;
            this.Alpha = alpha;
            this.IsKeyFrame = isKeyFrame;
        }

        public byte[] Data { get; }

        /// <summary>
        /// The transparency, for <see cref="XmfWebMWriter"/> and <see cref="XmfVideoDecoder"/>. It is null if
        /// <see cref="XmfVpxEncoderOptions.Transparency"/> is not set.
        /// </summary>
        public byte[] Alpha { get; }

        /// <summary>Whether the frame can be decoded without the previous ones.</summary>
        public bool IsKeyFrame { get; }
    }

    public enum XmfVpxEncoderErrorCode
    {
        NoError = 0,
        MemoryError = 1,
        VpxError = 2,
        InvalidParam = 3,
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct XmfVpxEncoderError
    {
        public XmfVpxEncoderErrorCode Code;

        /// <summary>The libvpx <c>vpx_codec_err_t</c> when <see cref="Code"/> is <see cref="XmfVpxEncoderErrorCode.VpxError"/>.</summary>
        public int VpxErrorCode;
    }

    public class XmfVpxEncoderException : Exception
    {
        public XmfVpxEncoderError Error { get; }

        public XmfVpxEncoderException(string message, XmfVpxEncoderError error)
            : base($"{message}: {error.Code}{(error.Code == XmfVpxEncoderErrorCode.VpxError ? $" {error.VpxErrorCode}" : "")}")
        {
            this.Error = error;
        }
    }

    [Flags]
    public enum XmfVpxEncodeFlags : uint
    {
        None = 0,

        /// <summary>Makes a frame that can be decoded without the previous ones.</summary>
        ForceKeyFrame = 1,
    }

    /// <summary>
    /// Encodes images with VP8 or VP9: those of a program in BGRA, or those of <see cref="XmfVpxDecoder"/>. An encoder can be used
    /// from any thread, but only by one at a time.
    /// </summary>
    public sealed class XmfVpxEncoder : IDisposable
    {
        private const int Unset = int.MinValue;

        private readonly EncoderHandle handle;

        private sealed class EncoderHandle : SafeHandleZeroOrMinusOneIsInvalid
        {
            private EncoderHandle() : base(ownsHandle: true) { }

            protected override bool ReleaseHandle()
            {
                Ffi.Destroy(this.handle);
                return true;
            }
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct QuantizerRange
        {
            public uint StructSize;
            public int MinQuantizer;
            public int MaxQuantizer;
            public int ImageFormat;
            public int Transparency;
            public int AlphaQuantizer;
        }

        private static class Ffi
        {
            private const string Lib = "xmf";

            [DllImport(Lib, EntryPoint = "XmfVpxEncoder_CreateEx")]
            public static extern EncoderHandle CreateEx(XmfVpxEncoderConfig config, in QuantizerRange range);

            // The duration is an `unsigned long`, whose size depends on the system.
            [DllImport(Lib, EntryPoint = "XmfVpxEncoder_EncodeFrame")]
            public static extern int EncodeFrame(EncoderHandle encoder, XmfVpxImageHandle image, long pts, UIntPtr duration, uint flags);

            [DllImport(Lib, EntryPoint = "XmfVpxEncoder_EncodeBgra")]
            public static extern int EncodeBgra(EncoderHandle encoder, IntPtr bgra, uint stride, long pts, UIntPtr duration, uint flags);

            [DllImport(Lib, EntryPoint = "XmfVpxEncoder_GetPacket")]
            public static extern IntPtr GetPacket(EncoderHandle encoder, ref IntPtr position);

            [DllImport(Lib, EntryPoint = "XmfVpxPacket_GetFrame")]
            public static extern IntPtr GetFrame(IntPtr packet);

            [DllImport(Lib, EntryPoint = "XmfVpxPacket_Destroy")]
            public static extern void DestroyPacket(IntPtr packet);

            [DllImport(Lib, EntryPoint = "XmfVpxFrame_GetFlags")]
            public static extern uint GetFlags(IntPtr frame);

            [DllImport(Lib, EntryPoint = "XmfVpxFrame_GetBuffer")]
            public static extern int GetBuffer(IntPtr frame, out IntPtr buffer, out UIntPtr size);

            [DllImport(Lib, EntryPoint = "XmfVpxFrame_GetAlpha")]
            public static extern int GetAlpha(IntPtr frame, out IntPtr buffer, out UIntPtr size);

            [DllImport(Lib, EntryPoint = "XmfVpxFrame_Destroy")]
            public static extern void DestroyFrame(IntPtr frame);

            [DllImport(Lib, EntryPoint = "XmfVpxEncoder_FreeEncodedFrame")]
            public static extern void FreeEncodedFrame(IntPtr output);

            [DllImport(Lib, EntryPoint = "XmfVpxEncoder_Destroy")]
            public static extern int Destroy(IntPtr encoder);

            [DllImport(Lib, EntryPoint = "XmfVpxEncoder_GetLastError")]
            public static extern XmfVpxEncoderError GetLastError(EncoderHandle encoder);

            [DllImport(Lib, EntryPoint = "XmfVpxEncoder_GetLastCreateError")]
            public static extern XmfVpxEncoderError GetLastCreateError();
        }

        /// <exception cref="XmfVpxEncoderException">A setting is not valid, or there is not enough memory.</exception>
        public XmfVpxEncoder(XmfVpxEncoderConfig config, XmfVpxEncoderOptions options = null)
        {
            QuantizerRange range = new QuantizerRange
            {
                StructSize = (uint)Marshal.SizeOf<QuantizerRange>(),
                MinQuantizer = options?.MinQuantizer ?? Unset,
                MaxQuantizer = options?.MaxQuantizer ?? Unset,
                ImageFormat = (int?)options?.ImageFormat ?? Unset,
                Transparency = (int?)options?.Transparency ?? Unset,
                AlphaQuantizer = options?.AlphaQuantizer ?? Unset,
            };
            this.handle = Ffi.CreateEx(config, in range);
            if (this.handle.IsInvalid)
            {
                this.handle.Dispose();
                throw new XmfVpxEncoderException("The encoder cannot be created", Ffi.GetLastCreateError());
            }
        }

        /// <summary>
        /// Encodes an image. Returns null if the encoder drops it, to stay under the bitrate.
        /// </summary>
        /// <param name="image">An image with the size of the encoder and its format, which 4:2:0 images usually have.</param>
        /// <param name="time">Time of the image, in units of the timebase. It must be after the one of the previous image.</param>
        /// <param name="duration">Duration of the image, in units of the timebase. It cannot be 0.</param>
        /// <exception cref="XmfVpxEncoderException">
        /// The image has another size or format, a time is not valid, or the encoder needs the transparency.
        /// </exception>
        /// <exception cref="InvalidOperationException">The decoder of the image was used or disposed since then.</exception>
        public XmfVpxEncodedFrame Encode(XmfVpxImage image, long time, uint duration, XmfVpxEncodeFlags flags = XmfVpxEncodeFlags.None)
        {
            if (image == null)
            {
                throw new ArgumentNullException(nameof(image));
            }

            this.Check(image.Read(source => Ffi.EncodeFrame(this.handle, source, time, (UIntPtr)duration, (uint)flags)));
            return this.TakeFrame();
        }

        /// <summary>
        /// Encodes an image in BGRA, which has the size of the encoder. Returns null if the encoder drops it, to stay under the
        /// bitrate.
        /// </summary>
        /// <remarks>
        /// The alpha is ignored, unless <see cref="XmfVpxEncoderOptions.Transparency"/> is set. The image is converted to the format of the encoder, with the colors of <see cref="XmfYCbCr"/>:
        /// BT.709 and the full range. The stream does not tell this: a WebM file must.
        /// </remarks>
        /// <param name="bgra">First row of the image, with 4 bytes per pixel. All its rows must be readable.</param>
        /// <param name="stride">Bytes between the starts of two rows, at least 4 times the width.</param>
        /// <param name="time">Time of the image, in units of the timebase. It must be after the one of the previous image.</param>
        /// <param name="duration">Duration of the image, in units of the timebase. It cannot be 0.</param>
        /// <exception cref="XmfVpxEncoderException">The pointer is null, the stride is too small, or a time is not valid.</exception>
        public XmfVpxEncodedFrame Encode(IntPtr bgra, uint stride, long time, uint duration, XmfVpxEncodeFlags flags = XmfVpxEncodeFlags.None)
        {
            this.Check(Ffi.EncodeBgra(this.handle, bgra, stride, time, (UIntPtr)duration, (uint)flags));
            return this.TakeFrame();
        }

        private XmfVpxEncodedFrame TakeFrame()
        {
            const uint KeyFrame = 1;

            IntPtr position = IntPtr.Zero;
            IntPtr packet = Ffi.GetPacket(this.handle, ref position);
            if (packet == IntPtr.Zero)
            {
                return null;
            }

            IntPtr frame = Ffi.GetFrame(packet);
            Ffi.DestroyPacket(packet);
            try
            {
                byte[] data = Copy(Ffi.GetBuffer(frame, out IntPtr buffer, out UIntPtr size), buffer, size);
                byte[] alpha = Copy(Ffi.GetAlpha(frame, out buffer, out size), buffer, size);
                return new XmfVpxEncodedFrame(data, alpha, (Ffi.GetFlags(frame) & KeyFrame) != 0);
            }
            finally
            {
                Ffi.DestroyFrame(frame);
            }
        }

        // Takes what a function returned. The result is null if the buffer is.
        private static byte[] Copy(int result, IntPtr buffer, UIntPtr size)
        {
            if (result != 0)
            {
                throw new OutOfMemoryException();
            }

            if (buffer == IntPtr.Zero)
            {
                return null;
            }

            try
            {
                byte[] copy = new byte[checked((int)size)];
                Marshal.Copy(buffer, copy, 0, copy.Length);
                return copy;
            }
            finally
            {
                Ffi.FreeEncodedFrame(buffer);
            }
        }

        public void Dispose()
        {
            this.handle.Dispose();
        }

        private void Check(int result)
        {
            if (result != 0)
            {
                throw new XmfVpxEncoderException("The image cannot be encoded", Ffi.GetLastError(this.handle));
            }
        }
    }
}
