using Microsoft.Win32.SafeHandles;
using System;
using System.Runtime.InteropServices;

namespace Devolutions.Cadeau
{
    /// <summary>
    /// Decodes the frames of an Opus track, such as those of <see cref="XmfWebMReader"/>. A decoder can be used from any thread,
    /// but only by one at a time.
    /// </summary>
    /// <remarks>After an error, the decoder can still be used for the next packets.</remarks>
    public sealed class XmfOpusDecoder : IDisposable
    {
        /// <summary>Samples of each channel in the longest packet, which has 120 ms, at 48000 Hz.</summary>
        public const int MaxPacketLength = 5760;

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

            [DllImport(Lib, EntryPoint = "XmfOpusDecoder_New")]
            public static extern DecoderHandle New(byte[] codecPrivate, UIntPtr size, uint sampleRate, uint channels);

            [DllImport(Lib, EntryPoint = "XmfOpusDecoder_Free")]
            public static extern void Free(IntPtr decoder);

            [DllImport(Lib, EntryPoint = "XmfOpusDecoder_Decode")]
            public static extern int Decode(DecoderHandle decoder, byte[] data, UIntPtr size, ulong time, long discardPadding, [Out] short[] samples, uint capacity, out ulong start);

            [DllImport(Lib, EntryPoint = "XmfOpusDecoder_Decode")]
            public static extern int Decode(DecoderHandle decoder, IntPtr data, UIntPtr size, ulong time, long discardPadding, [Out] short[] samples, uint capacity, out ulong start);

            [DllImport(Lib, EntryPoint = "XmfOpusDecoder_Reset")]
            public static extern int Reset(DecoderHandle decoder);
        }

        /// <summary>1 or 2.</summary>
        public int Channels { get; }

        /// <summary>Creates a decoder that converts the sound to a format.</summary>
        /// <param name="codecPrivate">
        /// Private data of the track, with its volume and the delay of its encoder. It can be null: there is then no delay.
        /// </param>
        /// <param name="sampleRate">48000, 24000, 16000, 12000 or 8000.</param>
        /// <param name="channels">1 or 2.</param>
        /// <exception cref="NotSupportedException">
        /// The format is not one of these, or the private data is damaged or for more than two channels.
        /// </exception>
        public XmfOpusDecoder(byte[] codecPrivate, int sampleRate = 48000, int channels = 2)
        {
            if (sampleRate <= 0 || channels < 1 || channels > 2)
            {
                throw new NotSupportedException($"The decoder does not support {channels} channels at {sampleRate} Hz");
            }

            codecPrivate = codecPrivate ?? Array.Empty<byte>();
            this.Channels = channels;
            this.handle = Ffi.New(codecPrivate, (UIntPtr)codecPrivate.Length, (uint)sampleRate, (uint)channels);
            if (this.handle == null || this.handle.IsInvalid)
            {
                throw new NotSupportedException("The decoder does not support this Opus track, or this sample rate");
            }
        }

        /// <summary>Creates a decoder for a track, that converts the sound to a format.</summary>
        /// <param name="track">Opus track.</param>
        /// <param name="sampleRate">48000, 24000, 16000, 12000 or 8000.</param>
        /// <param name="channels">1 or 2.</param>
        /// <exception cref="NotSupportedException">
        /// The track is not an Opus one with one or two channels, or the format is not one of these.
        /// </exception>
        public XmfOpusDecoder(XmfWebMTrack track, int sampleRate = 48000, int channels = 2)
            : this(GetCodecPrivate(track), sampleRate, channels)
        {
        }

        private static byte[] GetCodecPrivate(XmfWebMTrack track)
        {
            if (track == null)
            {
                throw new ArgumentNullException(nameof(track));
            }

            return track.Codec == XmfWebMCodec.Opus
                ? track.CodecPrivate
                : throw new NotSupportedException($"There is no sound decoder for {track.Codec}");
        }

        /// <summary>
        /// Decodes a packet. The packets must come in order. This removes the delay of the encoder, so that the sound has the right
        /// time.
        /// </summary>
        /// <param name="data">The packet, which cannot be empty.</param>
        /// <param name="time">Time of the packet, in nanoseconds.</param>
        /// <param name="discardPadding">Nanoseconds to remove from the end of the packet.</param>
        /// <param name="samples">
        /// Receives the samples. With two channels, they alternate, and the left one is first. There must be room for the whole
        /// packet: <see cref="MaxPacketLength"/> * <see cref="Channels"/> is always enough.
        /// </param>
        /// <param name="start">Time of the first sample, in nanoseconds.</param>
        /// <returns>The number of samples of each channel, which can be 0 at the start of a track.</returns>
        /// <exception cref="XmfDecodeException">The packet is damaged, or there is not enough room.</exception>
        public int Decode(byte[] data, ulong time, long discardPadding, short[] samples, out ulong start)
        {
            if (data == null)
            {
                throw new ArgumentNullException(nameof(data));
            }

            uint capacity = this.GetCapacity(samples);
            return XmfDecodeException.Check(Ffi.Decode(this.handle, data, (UIntPtr)data.Length, time, discardPadding, samples, capacity, out start));
        }

        /// <summary>Decodes a frame of <see cref="XmfWebMReader"/>, which must be of the right track.</summary>
        /// <param name="frame">The frame.</param>
        /// <param name="samples">See <see cref="Decode(byte[], ulong, long, short[], out ulong)"/>.</param>
        /// <param name="start">Time of the first sample, in nanoseconds.</param>
        /// <returns>The number of samples of each channel, which can be 0 at the start of a track.</returns>
        /// <exception cref="XmfDecodeException">The frame is damaged, or there is not enough room.</exception>
        public int Decode(in XmfWebMFrame frame, short[] samples, out ulong start)
        {
            uint capacity = this.GetCapacity(samples);
            return XmfDecodeException.Check(Ffi.Decode(this.handle, frame.Data, frame.Size, frame.Time, frame.DiscardPadding, samples, capacity, out start));
        }

        private uint GetCapacity(short[] samples)
        {
            return samples == null
                ? throw new ArgumentNullException(nameof(samples))
                : (uint)(samples.Length / this.Channels);
        }

        /// <summary>Forgets the previous packets. Call it after a seek.</summary>
        /// <remarks>
        /// The first samples after this are not right. So seek to 80 ms before the time that you want, or more, and ignore the
        /// samples before it.
        /// </remarks>
        public void Reset()
        {
            XmfDecodeException.Check(Ffi.Reset(this.handle));
        }

        public void Dispose()
        {
            this.handle.Dispose();
        }
    }
}
