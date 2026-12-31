using System;
using System.Runtime.InteropServices;
using System.Text;

namespace Devolutions.Cadeau
{
    /// <summary>
    /// Tells what the signatures of a WebM file prove. <see cref="XmfRecorder.SetSigningKey"/> makes signed recordings (Ed25519).
    /// </summary>
    /// <remarks>
    /// A right signature proves that the one who recorded had the private key, and that the frames, their times, the settings of the
    /// tracks, the tags, the chapters, the title and the date are as they were. It does not prove when the file was recorded: whoever
    /// has the private key can write any date, and sign anything.
    ///
    /// A repaired file keeps its signatures, which stay right up to the first damage. All the other copies have none, since they are
    /// not what was signed.
    /// </remarks>
    public sealed class XmfWebMSignature
    {
        /// <summary>Size of a private or public key in bytes.</summary>
        public const int KeySize = 32;

        private static class Ffi
        {
            [StructLayout(LayoutKind.Sequential)]
            public struct Info
            {
                public uint StructSize;
                public uint HasEnd;
                public ulong Time;
            }

            [DllImport("xmf", EntryPoint = "XmfWebM_GetPublicKey")]
            public static extern int GetPublicKey(byte[] key, [Out] byte[] publicKey);

            [DllImport("xmf", EntryPoint = "XmfWebM_CheckSignature")]
            public static extern int CheckSignature(byte[] path, byte[] publicKey, ref Info info);
        }

        private XmfWebMSignature(ulong time, bool hasEnd)
        {
            Time = time;
            HasEnd = hasEnd;
        }

        /// <summary>
        /// Time up to which nothing was changed, in nanoseconds. With <see cref="HasEnd"/>, it is the end of the recording.
        /// </summary>
        public ulong Time { get; }

        /// <summary>
        /// Whether the end of the recording is signed too. If not, the recording was interrupted or is not finished, or somebody
        /// removed the end: this looks the same.
        /// </summary>
        public bool HasEnd { get; }

        /// <summary>Computes the public key that goes with a private key. Give it to those who check the files.</summary>
        /// <param name="key">32 bytes from a random generator that is made for keys.</param>
        /// <exception cref="XmfWebMException">The native library has no signatures.</exception>
        public static byte[] GetPublicKey(byte[] key)
        {
            CheckKey(key, nameof(key));
            byte[] publicKey = new byte[KeySize];
            XmfWebMException.Check(Ffi.GetPublicKey(key, publicKey));
            return publicKey;
        }

        /// <summary>
        /// Checks that a file is as the owner of a key signed it. This reads the whole file. An encrypted file does not need its key.
        /// Look at <see cref="HasEnd"/> too: a file without its end is not an error.
        /// </summary>
        /// <param name="publicKey">32 bytes, which must come from someone you trust, not from the file or its sender.</param>
        /// <exception cref="XmfWebMException">
        /// The file cannot be read. <see cref="XmfWebMError.Signature"/> means that it is not signed, was changed or is damaged, or
        /// that another key signed it.
        /// </exception>
        public static XmfWebMSignature Check(string path, byte[] publicKey)
        {
            byte[] pathBytes = Encoding.UTF8.GetBytes((path ?? throw new ArgumentNullException(nameof(path))) + "\0");
            CheckKey(publicKey, nameof(publicKey));
            var info = new Ffi.Info { StructSize = (uint)Marshal.SizeOf<Ffi.Info>() };
            XmfWebMException.Check(Ffi.CheckSignature(pathBytes, publicKey, ref info));
            return new XmfWebMSignature(info.Time, info.HasEnd != 0);
        }

        /// <summary>The native functions read 32 bytes, whatever the size of the array is.</summary>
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
