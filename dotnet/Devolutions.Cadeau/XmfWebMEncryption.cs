using System;
using System.Runtime.InteropServices;
using System.Text;

namespace Devolutions.Cadeau
{
    /// <summary>
    /// Encrypts and decrypts WebM files that exist, with AES-128 as WebM defines it.
    /// <see cref="XmfRecorder.SetEncryptionKey"/> makes encrypted recordings, and <see cref="XmfWebMReader.AddKey"/> reads them.
    ///
    /// The times and sizes of the frames, the tags, the chapters, the title and the ID of the key are not hidden. Nor does this
    /// tell whether somebody changed the file: see <see cref="XmfWebMSignature"/>.
    ///
    /// Files that the first versions encrypted can lose sound or pictures in browsers. <see cref="ChangeKey"/> makes a right
    /// copy, also with the same key.
    /// </summary>
    public static class XmfWebMEncryption
    {
        /// <summary>Size of a key in bytes.</summary>
        public const int KeySize = 16;

        private static class Ffi
        {
            [DllImport("xmf", EntryPoint = "XmfWebM_ChangeKey")]
            public static extern int ChangeKey(byte[] inputPath, byte[] outputPath, byte[] oldKey, byte[] newKey, byte[] newKeyId, uint newKeyIdSize);
        }

        /// <summary>
        /// Copies a WebM file with another key, without encoding it again. The input does not change: delete it if it must not
        /// stay. Without a new key, anyone can read the copy.
        /// </summary>
        /// <param name="oldKey">16 bytes, or null if the input is not encrypted.</param>
        /// <param name="newKey">16 bytes, or null for a copy that is not encrypted.</param>
        /// <param name="newKeyId">
        /// Tells which key it is, from 1 to 64 bytes. Anyone can read it in the file. It is not used without a new key.
        /// </param>
        /// <exception cref="XmfWebMException">
        /// A file cannot be used. <see cref="XmfWebMError.Encoded"/> means that the input needs a key, or several ones, and
        /// <see cref="XmfWebMError.WrongKey"/> that the old key is wrong, or that the input is not encrypted. The output is not
        /// touched then. In a file without video, a wrong key is not found, and gives noise.
        /// </exception>
        public static void ChangeKey(string inputPath, string outputPath, byte[] oldKey, byte[] newKey, byte[] newKeyId)
        {
            byte[] input = Encoding.UTF8.GetBytes((inputPath ?? throw new ArgumentNullException(nameof(inputPath))) + "\0");
            byte[] output = Encoding.UTF8.GetBytes((outputPath ?? throw new ArgumentNullException(nameof(outputPath))) + "\0");
            if (oldKey != null)
            {
                CheckKey(oldKey, nameof(oldKey));
            }

            if (newKey != null)
            {
                CheckKey(newKey, nameof(newKey));
            }

            uint idSize = (uint)(newKeyId?.Length ?? 0);
            XmfWebMException.Check(Ffi.ChangeKey(input, output, oldKey, newKey, newKeyId, idSize));
        }

        /// <summary>The native functions read 16 bytes, whatever the size of the array is.</summary>
        internal static void CheckKey(byte[] key, string name)
        {
            if (key == null)
            {
                throw new ArgumentNullException(name);
            }

            if (key.Length != KeySize)
            {
                throw new ArgumentException($"A key has {KeySize} bytes.", name);
            }
        }
    }
}
