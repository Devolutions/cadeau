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

            [DllImport(Lib, EntryPoint = "XmfVpxEncoder_GetEncodedFrame")]
            public static extern int GetEncodedFrame(EncoderHandle encoder, out IntPtr output, out UIntPtr size);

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
        /// <exception cref="XmfVpxEncoderException">The image has another size or format, or a time is not valid.</exception>
        /// <exception cref="InvalidOperationException">The decoder of the image was used or disposed since then.</exception>
        public byte[] Encode(XmfVpxImage image, long time, uint duration, XmfVpxEncodeFlags flags = XmfVpxEncodeFlags.None)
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
        /// The alpha is ignored. The image is converted to the format of the encoder, with the colors of <see cref="XmfYCbCr"/>:
        /// BT.709 and the full range. The stream does not tell this: a WebM file must.
        /// </remarks>
        /// <param name="bgra">First row of the image, with 4 bytes per pixel. All its rows must be readable.</param>
        /// <param name="stride">Bytes between the starts of two rows, at least 4 times the width.</param>
        /// <param name="time">Time of the image, in units of the timebase. It must be after the one of the previous image.</param>
        /// <param name="duration">Duration of the image, in units of the timebase. It cannot be 0.</param>
        /// <exception cref="XmfVpxEncoderException">The pointer is null, the stride is too small, or a time is not valid.</exception>
        public byte[] Encode(IntPtr bgra, uint stride, long time, uint duration, XmfVpxEncodeFlags flags = XmfVpxEncodeFlags.None)
        {
            this.Check(Ffi.EncodeBgra(this.handle, bgra, stride, time, (UIntPtr)duration, (uint)flags));
            return this.TakeFrame();
        }

        private byte[] TakeFrame()
        {
            this.Check(Ffi.GetEncodedFrame(this.handle, out IntPtr output, out UIntPtr size));
            if (output == IntPtr.Zero)
            {
                return null;
            }

            try
            {
                byte[] frame = new byte[checked((int)size)];
                Marshal.Copy(output, frame, 0, frame.Length);
                return frame;
            }
            finally
            {
                Ffi.FreeEncodedFrame(output);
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
