using Microsoft.Win32.SafeHandles;
using System;
using System.Runtime.InteropServices;

namespace Devolutions.Cadeau
{
    /// <summary>Codecs of <see cref="XmfAudioDecoder"/>. They have the same values in <see cref="XmfWebMCodec"/>.</summary>
    public enum XmfAudioCodec : uint
    {
        /// <summary>With one or two channels.</summary>
        Opus = 4,

        /// <summary>With up to 8 channels.</summary>
        Vorbis = 5,
    }

    /// <summary>
    /// Decodes the frames of a sound track, such as those of <see cref="XmfWebMReader"/>. A decoder can be used from any thread,
    /// but only by one at a time.
    /// </summary>
    /// <remarks>
    /// The sound keeps its rate and its channels. <see cref="XmfOpusDecoder"/> can convert Opus to other ones. After an error, the
    /// decoder can still be used for the next packets.
    /// </remarks>
    public sealed class XmfAudioDecoder : IDisposable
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

            [DllImport(Lib, EntryPoint = "XmfAudioDecoder_New")]
            public static extern DecoderHandle New(uint codec, byte[] codecPrivate, UIntPtr size, ulong codecDelay, out int error);

            [DllImport(Lib, EntryPoint = "XmfAudioDecoder_Free")]
            public static extern void Free(IntPtr decoder);

            [DllImport(Lib, EntryPoint = "XmfAudioDecoder_GetFormat")]
            public static extern int GetFormat(DecoderHandle decoder, out uint sampleRate, out uint channels, out uint maxPacketLength);

            [DllImport(Lib, EntryPoint = "XmfAudioDecoder_Decode")]
            public static extern int Decode(DecoderHandle decoder, byte[] data, UIntPtr size, ulong time, long discardPadding, [Out] short[] samples, uint capacity, out ulong start);

            [DllImport(Lib, EntryPoint = "XmfAudioDecoder_Decode")]
            public static extern int Decode(DecoderHandle decoder, IntPtr data, UIntPtr size, ulong time, long discardPadding, [Out] short[] samples, uint capacity, out ulong start);

            [DllImport(Lib, EntryPoint = "XmfAudioDecoder_DecodeFloat")]
            public static extern int DecodeFloat(DecoderHandle decoder, byte[] data, UIntPtr size, ulong time, long discardPadding, [Out] float[] samples, uint capacity, out ulong start);

            [DllImport(Lib, EntryPoint = "XmfAudioDecoder_DecodeFloat")]
            public static extern int DecodeFloat(DecoderHandle decoder, IntPtr data, UIntPtr size, ulong time, long discardPadding, [Out] float[] samples, uint capacity, out ulong start);

            [DllImport(Lib, EntryPoint = "XmfAudioDecoder_Reset")]
            public static extern int Reset(DecoderHandle decoder);
        }

        /// <summary>Samples per second. This is always 48000 for Opus.</summary>
        public int SampleRate { get; }

        /// <summary>Number of channels. The samples alternate, in this order:
        /// <list type="bullet">
        /// <item><description>2: left, right</description></item>
        /// <item><description>3: left, center, right</description></item>
        /// <item><description>4: front left, front right, back left, back right</description></item>
        /// <item><description>5: front left, center, front right, back left, back right</description></item>
        /// <item><description>6: front left, center, front right, back left, back right, low frequencies</description></item>
        /// <item><description>7: front left, center, front right, side left, side right, back center, low frequencies</description></item>
        /// <item><description>8: front left, center, front right, side left, side right, back left, back right, low frequencies</description></item>
        /// </list>
        /// </summary>
        public int Channels { get; }

        /// <summary>The most samples that a packet can have, for each channel.</summary>
        public int MaxPacketLength { get; }

        /// <summary>Creates a decoder.</summary>
        /// <param name="codec">Codec of the track.</param>
        /// <param name="codecPrivate">Private data of the track.</param>
        /// <param name="codecDelay">
        /// <see cref="XmfWebMTrack.CodecDelay"/>, in nanoseconds. Opus uses the one of the private data instead.
        /// </param>
        /// <exception cref="XmfDecodeException">
        /// There is no decoder for so many channels, or the private data is damaged or asks for too much memory.
        /// </exception>
        public XmfAudioDecoder(XmfAudioCodec codec, byte[] codecPrivate, ulong codecDelay = 0)
        {
            codecPrivate = codecPrivate ?? Array.Empty<byte>();
            this.handle = Ffi.New((uint)codec, codecPrivate, (UIntPtr)codecPrivate.Length, codecDelay, out int error);
            XmfDecodeException.Check(error);

            XmfDecodeException.Check(Ffi.GetFormat(this.handle, out uint sampleRate, out uint channels, out uint maxPacketLength));
            this.SampleRate = checked((int)sampleRate);
            this.Channels = (int)channels;
            this.MaxPacketLength = (int)maxPacketLength;
        }

        /// <summary>Creates a decoder for a track, with its private data and its delay.</summary>
        /// <param name="track">Sound track.</param>
        /// <exception cref="NotSupportedException">There is no sound decoder for the codec of this track.</exception>
        /// <exception cref="XmfDecodeException">See the other constructor.</exception>
        public XmfAudioDecoder(XmfWebMTrack track)
            : this(GetCodec(track), track.CodecPrivate, track.CodecDelay)
        {
        }

        private static XmfAudioCodec GetCodec(XmfWebMTrack track)
        {
            if (track == null)
            {
                throw new ArgumentNullException(nameof(track));
            }

            switch (track.Codec)
            {
                case XmfWebMCodec.Opus:
                    return XmfAudioCodec.Opus;
                case XmfWebMCodec.Vorbis:
                    return XmfAudioCodec.Vorbis;
                default:
                    throw new NotSupportedException($"There is no sound decoder for {track.Codec}");
            }
        }

        /// <summary>
        /// Decodes a packet to 16-bit samples. The packets must come in order. This removes the delay of the encoder, so that the
        /// sound has the right time.
        /// </summary>
        /// <param name="data">The packet, which cannot be empty.</param>
        /// <param name="time">Time of the packet, in nanoseconds.</param>
        /// <param name="discardPadding">Nanoseconds to remove from the end of the packet.</param>
        /// <param name="samples">
        /// Receives the samples. See <see cref="Channels"/> for their order. There must be room for the whole packet:
        /// <see cref="MaxPacketLength"/> * <see cref="Channels"/> is always enough.
        /// </param>
        /// <param name="start">Time of the first sample, in nanoseconds.</param>
        /// <returns>
        /// The number of samples of each channel, which can be 0 at the start of a track. With Vorbis, it is always 0 for the first
        /// packet, and for the first one after a seek or a damaged packet.
        /// </returns>
        /// <exception cref="XmfDecodeException">The packet is damaged, or there is not enough room.</exception>
        public int Decode(byte[] data, ulong time, long discardPadding, short[] samples, out ulong start)
        {
            CheckData(data);
            uint capacity = this.GetCapacity(samples);
            return XmfDecodeException.Check(Ffi.Decode(this.handle, data, (UIntPtr)data.Length, time, discardPadding, samples, capacity, out start));
        }

        /// <summary>Decodes a frame of <see cref="XmfWebMReader"/>, which must be of the right track.</summary>
        /// <param name="frame">The frame.</param>
        /// <param name="samples">See <see cref="Decode(byte[], ulong, long, short[], out ulong)"/>.</param>
        /// <param name="start">Time of the first sample, in nanoseconds.</param>
        /// <returns>See <see cref="Decode(byte[], ulong, long, short[], out ulong)"/>.</returns>
        /// <exception cref="XmfDecodeException">The frame is damaged, or there is not enough room.</exception>
        public int Decode(in XmfWebMFrame frame, short[] samples, out ulong start)
        {
            uint capacity = this.GetCapacity(samples);
            return XmfDecodeException.Check(Ffi.Decode(this.handle, frame.Data, frame.Size, frame.Time, frame.DiscardPadding, samples, capacity, out start));
        }

        /// <summary>
        /// Same as <see cref="Decode(byte[], ulong, long, short[], out ulong)"/>, with floating-point samples. Their range is from -1
        /// to 1, but loud sounds can be a little over it.
        /// </summary>
        /// <param name="data">The packet, which cannot be empty.</param>
        /// <param name="time">Time of the packet, in nanoseconds.</param>
        /// <param name="discardPadding">Nanoseconds to remove from the end of the packet.</param>
        /// <param name="samples">Receives the samples.</param>
        /// <param name="start">Time of the first sample, in nanoseconds.</param>
        /// <returns>The number of samples of each channel.</returns>
        /// <exception cref="XmfDecodeException">The packet is damaged, or there is not enough room.</exception>
        public int Decode(byte[] data, ulong time, long discardPadding, float[] samples, out ulong start)
        {
            CheckData(data);
            uint capacity = this.GetCapacity(samples);
            return XmfDecodeException.Check(Ffi.DecodeFloat(this.handle, data, (UIntPtr)data.Length, time, discardPadding, samples, capacity, out start));
        }

        /// <summary>
        /// Decodes a frame of <see cref="XmfWebMReader"/> to floating-point samples. The frame must be of the right track.
        /// </summary>
        /// <param name="frame">The frame.</param>
        /// <param name="samples">Receives the samples.</param>
        /// <param name="start">Time of the first sample, in nanoseconds.</param>
        /// <returns>The number of samples of each channel.</returns>
        /// <exception cref="XmfDecodeException">The frame is damaged, or there is not enough room.</exception>
        public int Decode(in XmfWebMFrame frame, float[] samples, out ulong start)
        {
            uint capacity = this.GetCapacity(samples);
            return XmfDecodeException.Check(Ffi.DecodeFloat(this.handle, frame.Data, frame.Size, frame.Time, frame.DiscardPadding, samples, capacity, out start));
        }

        private static void CheckData(byte[] data)
        {
            if (data == null)
            {
                throw new ArgumentNullException(nameof(data));
            }
        }

        private uint GetCapacity(Array samples)
        {
            return samples == null
                ? throw new ArgumentNullException(nameof(samples))
                : (uint)(samples.Length / this.Channels);
        }

        /// <summary>Forgets the previous packets. Call it after a seek.</summary>
        /// <remarks>
        /// Seek to an earlier time than the one that you want, and ignore the samples before it: 80 ms or more with Opus, and one
        /// packet with Vorbis.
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
