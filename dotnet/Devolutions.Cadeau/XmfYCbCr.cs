using System;
using System.Runtime.InteropServices;

namespace Devolutions.Cadeau
{
    /// <summary>
    /// Converts images between BGRA and YCbCr with 8 bits, BT.709 and the full range: the colors of the recordings of
    /// <see cref="XmfRecorder"/>. <see cref="XmfVideoDecoder"/> converts its own pictures, whatever their colors are.
    /// </summary>
    public static class XmfYCbCr
    {
        private static class Ffi
        {
            private const string Lib = "xmf";

            [DllImport(Lib, EntryPoint = "Xpp_RGBToYCbCr420_8u_P3AC4R")]
            public static extern int FromBgra420(IntPtr source, int step, IntPtr[] planes, int[] steps, uint width, uint height);

            [DllImport(Lib, EntryPoint = "Xpp_RGBToYCbCr444_8u_P3AC4R")]
            public static extern int FromBgra444(IntPtr source, int step, IntPtr[] planes, int[] steps, uint width, uint height);

            [DllImport(Lib, EntryPoint = "Xpp_YCbCr420ToRGB_8u_P3AC4R")]
            public static extern int ToBgra420(IntPtr[] planes, int[] steps, IntPtr destination, int step, uint width, uint height);

            [DllImport(Lib, EntryPoint = "Xpp_YCbCr444ToRGB_8u_P3AC4R")]
            public static extern int ToBgra444(IntPtr[] planes, int[] steps, IntPtr destination, int step, uint width, uint height);
        }

        /// <summary>Converts BGRA to YCbCr. The alpha is ignored.</summary>
        /// <remarks>
        /// With <see cref="XmfChromaFormat.I420"/>, use an even width and height: the last column or row of an odd size gets pale
        /// colors. <see cref="XmfVpxEncoder"/> does not have this limit for its BGRA images.
        /// </remarks>
        /// <param name="format">
        /// <see cref="XmfChromaFormat.I420"/>, where U and V have half the width and half the height, rounded up, or
        /// <see cref="XmfChromaFormat.I444"/>, where they have the size of the image.
        /// </param>
        /// <param name="bgra">First row of the image, with 4 bytes per pixel.</param>
        /// <param name="stride">Bytes between the starts of two rows of the image. It is negative if the last row comes first.</param>
        /// <param name="planes">First rows of Y, U and V, which receive the result.</param>
        /// <param name="strides">Bytes between the starts of two rows of Y, U and V.</param>
        /// <exception cref="ArgumentException">
        /// The format is another one, a pointer is null, a stride is smaller than a row, or the image is too large. This cannot check
        /// the size of the memory.
        /// </exception>
        public static void FromBgra(XmfChromaFormat format, IntPtr bgra, int stride, IntPtr[] planes, int[] strides, uint width, uint height)
        {
            CheckRows(format, stride, planes, strides, width);
            Check(format == XmfChromaFormat.I444
                ? Ffi.FromBgra444(bgra, stride, planes, strides, width, height)
                : Ffi.FromBgra420(bgra, stride, planes, strides, width, height));
        }

        /// <summary>Converts YCbCr to BGRA, with an alpha of 255. The parameters are those of <see cref="FromBgra"/>.</summary>
        /// <param name="planes">First rows of Y, U and V.</param>
        /// <param name="bgra">First row of the image, which receives the result.</param>
        /// <exception cref="ArgumentException">Same as <see cref="FromBgra"/>.</exception>
        public static void ToBgra(XmfChromaFormat format, IntPtr[] planes, int[] strides, IntPtr bgra, int stride, uint width, uint height)
        {
            CheckRows(format, stride, planes, strides, width);
            Check(format == XmfChromaFormat.I444
                ? Ffi.ToBgra444(planes, strides, bgra, stride, width, height)
                : Ffi.ToBgra420(planes, strides, bgra, stride, width, height));
        }

        // Native code checks neither the number of planes nor the strides.
        private static void CheckRows(XmfChromaFormat format, int stride, IntPtr[] planes, int[] strides, uint width)
        {
            if (planes?.Length != 3 || strides?.Length != 3)
            {
                throw new ArgumentException("Y, U and V are needed, with their strides");
            }

            long chromaWidth = format switch
            {
                XmfChromaFormat.I420 => ((long)width + 1) / 2,
                XmfChromaFormat.I444 => width,
                _ => throw new ArgumentException($"There is no conversion for {format}", nameof(format)),
            };
            if (Math.Abs((long)stride) < 4L * width || Math.Abs((long)strides[0]) < width
                || Math.Abs((long)strides[1]) < chromaWidth || Math.Abs((long)strides[2]) < chromaWidth)
            {
                throw new ArgumentException("A stride is smaller than a row");
            }
        }

        private static void Check(int status)
        {
            if (status != 0)
            {
                throw new ArgumentException("A pointer is null, or the image is too large");
            }
        }
    }
}
