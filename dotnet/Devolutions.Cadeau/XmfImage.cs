using System;
using System.IO;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
using System.Text;

namespace Devolutions.Cadeau
{
    public class XmfImage
    {
        private unsafe class ffi
        {
            [DllImport("xmf", EntryPoint="XmfImage_LoadFile")]
            [return: MarshalAs(UnmanagedType.U1)]
            public static extern bool LoadFile_ptr(
                [MarshalAs(UnmanagedType.LPStr)] string filename,
                ref IntPtr data, ref uint width, ref uint height, ref uint step);

            [DllImport("xmf", EntryPoint="XmfImage_LoadFile")]
            [return: MarshalAs(UnmanagedType.U1)]
            public static extern bool LoadFile_raw(
                [MarshalAs(UnmanagedType.LPStr)] string filename,
                ref byte* data, ref uint width, ref uint height, ref uint step);

            [DllImport("xmf", EntryPoint="XmfImage_SaveFile")]
            [return: MarshalAs(UnmanagedType.U1)]
            public static extern bool SaveFile_ptr(
                [MarshalAs(UnmanagedType.LPStr)] string filename,
                IntPtr data, uint width, uint height, uint step);

            [DllImport("xmf", EntryPoint="XmfImage_SaveFile")]
            [return: MarshalAs(UnmanagedType.U1)]
            public static extern bool SaveFile_raw(
                [MarshalAs(UnmanagedType.LPStr)] string filename,
                byte* data, uint width, uint height, uint step);

            [DllImport("xmf", EntryPoint="XmfWebP_SaveFile")]
            [return: MarshalAs(UnmanagedType.U1)]
            public static extern bool SaveWebP(
                byte[] filename,
                IntPtr data, uint width, uint height, uint step, uint quality);

            [DllImport("xmf", EntryPoint="XmfWebP_SaveLosslessFile")]
            [return: MarshalAs(UnmanagedType.U1)]
            public static extern bool SaveLosslessWebP(
                byte[] filename,
                IntPtr data, uint width, uint height, uint step, uint level);

            [DllImport("xmf", EntryPoint="XmfWebP_SaveMemory")]
            [return: MarshalAs(UnmanagedType.U1)]
            public static extern bool EncodeWebP(
                IntPtr data, uint width, uint height, uint step, uint quality,
                out IntPtr file, out UIntPtr fileSize);

            [DllImport("xmf", EntryPoint="XmfJpeg_SaveFile")]
            [return: MarshalAs(UnmanagedType.U1)]
            public static extern bool SaveJpeg(
                byte[] filename,
                IntPtr data, uint width, uint height, uint step, uint quality);

            [DllImport("xmf", EntryPoint="XmfJpeg_SaveMemory")]
            [return: MarshalAs(UnmanagedType.U1)]
            public static extern bool EncodeJpeg(
                IntPtr data, uint width, uint height, uint step, uint quality,
                out IntPtr file, out UIntPtr fileSize);

            [DllImport("xmf", EntryPoint="XmfAvif_SaveFile")]
            [return: MarshalAs(UnmanagedType.U1)]
            public static extern bool SaveAvif(
                byte[] filename,
                IntPtr data, uint width, uint height, uint step, uint quality);

            [DllImport("xmf", EntryPoint="XmfAvif_SaveMemory")]
            [return: MarshalAs(UnmanagedType.U1)]
            public static extern bool EncodeAvif(
                IntPtr data, uint width, uint height, uint step, uint quality,
                out IntPtr file, out UIntPtr fileSize);

            [DllImport("xmf", EntryPoint="XmfImage_FreeData")]
            public static extern void FreeData(IntPtr data);
        }

        /// <summary>
        /// Loads a PNG, BMP, WebP, JPEG or AVIF file, depending on its extension.
        /// </summary>
        /// <param name="data">Receives BGRA pixels. Give them to FreeData.</param>
        /// <returns>False if the file cannot be read, or if it is not a valid image.</returns>
        public static bool LoadFile(string filename, ref IntPtr data, ref uint width, ref uint height, ref uint step)
        {
            unsafe {
                return ffi.LoadFile_ptr(filename, ref data, ref width, ref height, ref step);
            }
        }

        /// <summary>
        /// Saves BGRA pixels to a PNG, BMP, WebP, JPEG or AVIF file, depending on its extension. No pixel changes, except in JPEG
        /// and AVIF files, which have the quality 90.
        /// </summary>
        public static bool SaveFile(string filename, IntPtr data, uint width, uint height, uint step)
        {
            unsafe {
                return ffi.SaveFile_ptr(filename, data, width, height, step);
            }
        }

        /// <summary>
        /// Saves BGRA pixels to a WebP file with small differences. The transparency does not change.
        /// </summary>
        /// <param name="quality">From 0, for the smallest file, to 100, for the best image. 75 is usual.</param>
        /// <returns>False if an argument is not valid, or if the file cannot be written.</returns>
        public static bool SaveWebP(string filename, IntPtr data, uint width, uint height, uint step, uint quality)
        {
            return ffi.SaveWebP(ToUtf8(filename), data, width, height, step, quality);
        }

        /// <summary>
        /// Saves BGRA pixels to a WebP file. No pixel changes, even transparent ones.
        /// </summary>
        /// <param name="level">From 0, the fastest, to 9, the smallest file. 6 is usual, and is what SaveFile uses.</param>
        /// <returns>False if an argument is not valid, or if the file cannot be written.</returns>
        public static bool SaveLosslessWebP(string filename, IntPtr data, uint width, uint height, uint step, uint level)
        {
            return ffi.SaveLosslessWebP(ToUtf8(filename), data, width, height, step, level);
        }

        /// <summary>Same as SaveWebP, but returns the file instead of saving it, or null after an error.</summary>
        public static byte[] EncodeWebP(IntPtr data, uint width, uint height, uint step, uint quality)
        {
            if (!ffi.EncodeWebP(data, width, height, step, quality, out IntPtr file, out UIntPtr fileSize))
            {
                return null;
            }

            return TakeFile(file, fileSize);
        }

        /// <summary>
        /// Saves BGRA pixels to a JPEG file, with small differences and without the transparency.
        /// </summary>
        /// <param name="quality">
        /// From 0, for the smallest file, to 100, for the best image. 75 is usual for photos. From 90, small colored text
        /// stays sharp. SaveFile uses 90.
        /// </param>
        /// <returns>False if an argument is not valid, or if the file cannot be written.</returns>
        public static bool SaveJpeg(string filename, IntPtr data, uint width, uint height, uint step, uint quality)
        {
            return ffi.SaveJpeg(ToUtf8(filename), data, width, height, step, quality);
        }

        /// <summary>Same as SaveJpeg, but returns the file instead of saving it, or null after an error.</summary>
        public static byte[] EncodeJpeg(IntPtr data, uint width, uint height, uint step, uint quality)
        {
            if (!ffi.EncodeJpeg(data, width, height, step, quality, out IntPtr file, out UIntPtr fileSize))
            {
                return null;
            }

            return TakeFile(file, fileSize);
        }

        /// <summary>
        /// Saves BGRA pixels to an AVIF file, with small differences, also in the transparency. The colors of invisible pixels
        /// are lost.
        /// </summary>
        /// <param name="quality">
        /// From 0, for the smallest file, to 100, for the best image. 75 is usual. SaveFile uses 90.
        /// </param>
        /// <returns>False if an argument is not valid, or if the file cannot be written.</returns>
        public static bool SaveAvif(string filename, IntPtr data, uint width, uint height, uint step, uint quality)
        {
            return ffi.SaveAvif(ToUtf8(filename), data, width, height, step, quality);
        }

        /// <summary>Same as SaveAvif, but returns the file instead of saving it, or null after an error.</summary>
        public static byte[] EncodeAvif(IntPtr data, uint width, uint height, uint step, uint quality)
        {
            if (!ffi.EncodeAvif(data, width, height, step, quality, out IntPtr file, out UIntPtr fileSize))
            {
                return null;
            }

            return TakeFile(file, fileSize);
        }

        private static byte[] TakeFile(IntPtr file, UIntPtr fileSize)
        {
            try
            {
                byte[] copy = new byte[checked((int)fileSize)];
                Marshal.Copy(file, copy, 0, copy.Length);
                return copy;
            }
            finally
            {
                ffi.FreeData(file);
            }
        }

        private static byte[] ToUtf8(string filename)
        {
            return filename == null ? null : Encoding.UTF8.GetBytes(filename + "\0");
        }

        public static void FreeData(IntPtr data)
        {
            ffi.FreeData(data);
        }
    }
}
