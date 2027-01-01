using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

namespace Devolutions.Cadeau
{
    /// <summary>How <see cref="XmfMp4Encryption"/> encrypts. Programs that play encrypted files know both.</summary>
    public enum XmfMp4Scheme : uint
    {
        /// <summary>
        /// Counter mode. This is the oldest one: almost all the programs have it, such as FFmpeg and browsers, but not those of Apple.
        /// </summary>
        Cenc = 1,

        /// <summary>
        /// Chained blocks. Only one block of 16 bytes out of ten is encrypted in the pictures. The programs of Apple need it.
        /// </summary>
        Cbcs = 2,
    }

    /// <summary>Key of an encrypted MP4 file, and its ID, which anyone can read in the file.</summary>
    public sealed class XmfMp4Key
    {
        /// <param name="id">16 bytes, which tell which key it is.</param>
        /// <param name="key">16 bytes. They are copied.</param>
        public XmfMp4Key(byte[] id, byte[] key)
        {
            XmfWebMEncryption.CheckKey(id, nameof(id));
            XmfWebMEncryption.CheckKey(key, nameof(key));
            Id = (byte[])id.Clone();
            Key = (byte[])key.Clone();
        }

        internal byte[] Id { get; }

        internal byte[] Key { get; }
    }

    /// <summary>
    /// Encrypts and decrypts MP4 files that exist, with AES-128 as the standard ISO/IEC 23001-7 defines it.
    ///
    /// The pictures, the sound and the subtitles are encrypted. Anyone can still read the times and the sizes of the frames, the codecs, the
    /// tags, the covers, the chapters and the IDs of the keys. Nor does this tell whether somebody changed the file.
    /// </summary>
    public static class XmfMp4Encryption
    {
        private const int IdSize = 16;

        private static class Ffi
        {
            [DllImport("xmf", EntryPoint = "XmfMp4_ChangeKey")]
            public static extern int ChangeKey(byte[] inputPath, byte[] outputPath, byte[] oldKeys, uint oldKeyCount, byte[] newKey, uint scheme);

            [DllImport("xmf", EntryPoint = "XmfMp4_GetKeyIds")]
            public static extern int GetKeyIds(byte[] path, byte[] ids, uint capacity);
        }

        /// <summary>
        /// Copies an MP4 file with another key, without encoding it again. The input does not change: delete it if it must not stay.
        /// Without a new key, anyone can read the copy. Nothing tells that an old key is wrong: the copy then only has noise.
        ///
        /// FFmpeg does not decrypt subtitles, and cannot read sound in ALAC or without compression once it is encrypted.
        /// </summary>
        /// <param name="oldKeys">Those that the input needs, or null if it is not encrypted. Others are not used.</param>
        /// <param name="newKey">The key of the copy, or null for a copy that is not encrypted. Prefer a new random one for each file.</param>
        /// <exception cref="XmfWebMException">
        /// A file cannot be used. <see cref="XmfWebMError.Encoded"/> means that the input needs another key, or is encrypted in a way that is
        /// not supported, and <see cref="XmfWebMError.WrongKey"/> that there are old keys but the input is not encrypted. The output is not
        /// touched then.
        /// </exception>
        public static void ChangeKey(
            string inputPath,
            string outputPath,
            IReadOnlyList<XmfMp4Key> oldKeys,
            XmfMp4Key newKey,
            XmfMp4Scheme scheme = XmfMp4Scheme.Cenc)
        {
            byte[] input = ToUtf8(inputPath, nameof(inputPath));
            byte[] output = ToUtf8(outputPath, nameof(outputPath));
            byte[] oldBytes = oldKeys == null ? null : ToBytes(oldKeys);
            byte[] newBytes = newKey == null ? null : ToBytes(new[] { newKey });
            try
            {
                uint count = (uint)(oldKeys?.Count ?? 0);
                XmfWebMException.Check(Ffi.ChangeKey(input, output, oldBytes, count, newBytes, (uint)scheme));
            }
            finally
            {
                // These are copies of the keys.
                Array.Clear(oldBytes ?? Array.Empty<byte>(), 0, oldBytes?.Length ?? 0);
                Array.Clear(newBytes ?? Array.Empty<byte>(), 0, newBytes?.Length ?? 0);
            }
        }

        /// <summary>Returns the IDs of the keys that a file needs. There are none if it is not encrypted.</summary>
        /// <exception cref="XmfWebMException">The file cannot be read.</exception>
        public static byte[][] GetKeyIds(string path)
        {
            byte[] input = ToUtf8(path, nameof(path));
            byte[] ids = new byte[8 * IdSize];
            int count = XmfWebMException.Check(Ffi.GetKeyIds(input, ids, 8));
            if (count > 8)
            {
                ids = new byte[count * IdSize];
                count = Math.Min(count, XmfWebMException.Check(Ffi.GetKeyIds(input, ids, (uint)count)));
            }

            byte[][] result = new byte[count][];
            for (int index = 0; index < count; index++)
            {
                result[index] = new byte[IdSize];
                Array.Copy(ids, index * IdSize, result[index], 0, IdSize);
            }

            return result;
        }

        /// <summary>Puts the keys together as the native functions read them: each ID, then its key.</summary>
        private static byte[] ToBytes(IReadOnlyList<XmfMp4Key> keys)
        {
            byte[] bytes = new byte[keys.Count * (IdSize + XmfWebMEncryption.KeySize)];
            for (int index = 0; index < keys.Count; index++)
            {
                XmfMp4Key key = keys[index] ?? throw new ArgumentNullException(nameof(keys));
                int start = index * (IdSize + XmfWebMEncryption.KeySize);
                key.Id.CopyTo(bytes, start);
                key.Key.CopyTo(bytes, start + IdSize);
            }

            return bytes;
        }

        private static byte[] ToUtf8(string path, string name)
        {
            return path == null ? throw new ArgumentNullException(name) : Encoding.UTF8.GetBytes(path + "\0");
        }
    }
}
